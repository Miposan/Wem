//! AgentClient — CLI 连 daemon 的 WebSocket JSON-RPC 客户端
//!
//! CLI（wem-tui）走这里连 daemon 的 /ws，不再进程内直连 wem-core。
//! 与桌面端（wem-web 的 ws.ts）走同一条协议，共享同一个 daemon 的运行态。
//!
//! 结构：
//! - 通用 AgentClient::rpc：发 JSON-RPC 请求，按 id 匹配响应
//! - AgentClient::subscribe_events：订阅 agent.event notification（转成 broadcast）
//! - 业务方法：agent（session/chat/model/stats）+ knowledge（documents/blocks）
//!
//! 事件流：后端 agent.chat 立即返回 ok，随后每个 AgentEvent 通过 agent.event
//! notification 推送，这里转成 broadcast::Sender<AgentEvent>，App 的 agent_rx 逻辑复用。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot, Mutex};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::daemon_api::DaemonApi;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::message::Message;
use wem_protocol::event::{AgentEvent, AgentEventNotification};
use wem_protocol::session::{CreateSessionRequest, SessionRoster, SessionSummary};
use wem_protocol::stats::StatsSnapshot;
use wem_protocol::knowledge::{Block, Document};

/// 写端类型（split 出的 sink 半边，Mutex 共享给并发 rpc）。
type WsWrite = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    WsMessage,
>;
/// 读端类型（每次连接产生一个，读 task 独占）
type WsRead = futures_util::stream::SplitStream<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
>;

/// daemon 的 JSON-RPC 客户端（连 /ws，断线自动重连）
/// rpc 响应通道（后台读 task resolve pending 时用）
type PendingRpc = oneshot::Sender<Result<Value, String>>;

/// 断线重连退避区间（1s 起步、翻倍增长、10s 封顶；重连成功重置）
const RECONNECT_BASE: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(10);
/// 读空闲判定窗口（连续 2 个窗口无任何消息 = 连接判死，主动断开重连；
/// 正常时 keepalive 的 ping/pong 会让每个窗口都有流量）
const IDLE_WINDOW: Duration = Duration::from_secs(30);
/// 单帧发送超时：写锁跨网络 await 持有，对端不读时 TCP 重试可达分钟级——
/// 超时即放弃本帧，避免一个卡死的发送阻塞所有并发 rpc
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// 连接共享态（跨重连存活：事件 broadcast 不断流重建，App 的 rx 不失效）
struct ConnState {
    url: String,
    write: Arc<Mutex<Option<WsWrite>>>,
    /// rpc 进行中：id → oneshot（后台读 task 收到响应时 resolve）
    pending: Arc<Mutex<HashMap<u64, PendingRpc>>>,
    next_id: AtomicU64,
    /// agent.event notification → broadcast（App 的 agent_rx 数据源；只放主 agent 事件）
    events_tx: broadcast::Sender<AgentEvent>,
    /// 子 agent 事件（agent_id → 事件）→ broadcast（App 的子 agent 观察数据源）
    sub_events_tx: broadcast::Sender<(String, AgentEvent)>,
    /// 当前观察的会话（daemon 广播所有会话的事件，TUI 单会话视角按此过滤；
    /// start_chat 发起时设置。同步锁：读路径在 async 读 task 里但无 await）
    focus: std::sync::RwLock<Option<String>>,
    /// 连接健康标志（header 状态点数据源）
    connected: AtomicBool,
}

pub struct AgentClient {
    state: Arc<ConnState>,
}

impl AgentClient {
    /// 连 daemon 的 /ws，启动监督循环（读分发 + 断线重连 + keepalive）。
    pub async fn connect(url: &str) -> Result<Self, String> {
        let (ws, _) = connect_async(url).await.map_err(|e| e.to_string())?;
        let (write, read) = ws.split();

        let state = Arc::new(ConnState {
            url: url.to_string(),
            write: Arc::new(Mutex::new(Some(write))),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            events_tx: broadcast::channel::<AgentEvent>(256).0,
            sub_events_tx: broadcast::channel::<(String, AgentEvent)>(256).0,
            focus: std::sync::RwLock::new(None),
            connected: AtomicBool::new(true),
        });

        tokio::spawn(supervise(state.clone(), read));
        tokio::spawn(keepalive(state.clone()));

        Ok(Self { state })
    }

    /// 发 JSON-RPC 请求，返回反序列化后的结果。
    async fn rpc<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, String> {
        let id = self.state.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.state.pending.lock().await.insert(id, tx);

        let req = wem_protocol::jsonrpc::Request::new(wem_protocol::jsonrpc::Id::Num(id as i64), method, params);
        {
            let mut write = self.state.write.lock().await;
            let Some(w) = write.as_mut() else {
                self.state.pending.lock().await.remove(&id);
                return Err("未连接 daemon（重连中）".to_string());
            };
            // 发送同样受 SEND_TIMEOUT 保护：写锁是全局串行点，一个卡死的
            // 发送会冻结所有后续 rpc（见 keepalive 注释）
            match tokio::time::timeout(SEND_TIMEOUT, w.send(WsMessage::Text(serde_json::to_string(&req).unwrap_or_default().into()))).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    self.state.pending.lock().await.remove(&id);
                    return Err(format!("rpc 发送失败: {e}"));
                }
                Err(_) => {
                    self.state.pending.lock().await.remove(&id);
                    return Err("rpc 发送超时".to_string());
                }
            }
        }

        match rx.await {
            Ok(Ok(v)) => serde_json::from_value(v).map_err(|e| e.to_string()),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("rpc 通道关闭".to_string()),
        }
    }

    /// 订阅 agent 事件流（broadcast::Receiver，App 的 agent_rx 用）。
    pub fn subscribe_events(&self) -> broadcast::Receiver<AgentEvent> {
        self.state.events_tx.subscribe()
    }

    /// 当前连接是否健康（header 状态点；false = 断线重连中）
    pub fn connected(&self) -> bool {
        self.state.connected.load(Ordering::Relaxed)
    }
}

// ─── 连接监督（读分发 + 断线重连）────────────────────────────

/// 监督循环：读当前连接 → 断开后指数退避重连 → 再读。连接态与 pending 的
/// 生命周期转换都在这里（断开 = 失败全部 pending + 标记失联）。
async fn supervise(state: Arc<ConnState>, first_read: WsRead) {
    let mut read = Some(first_read);
    loop {
        if let Some(r) = read.take() {
            run_read(&state, r).await; // 返回 = 连接断
        }
        // ── 断开处理 ──
        state.connected.store(false, Ordering::Relaxed);
        let mut pending = state.pending.lock().await;
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err("连接已断开".to_string()));
        }
        drop(pending);

        // ── 重连（退避）──
        let mut delay = RECONNECT_BASE;
        loop {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(RECONNECT_MAX);
            if let Ok((ws, _)) = connect_async(state.url.as_str()).await {
                let (write, r) = ws.split();
                *state.write.lock().await = Some(write);
                state.connected.store(true, Ordering::Relaxed);
                read = Some(r);
                break;
            }
        }
    }
}

/// 单次连接的读循环：response 匹配 pending、notification 转事件。
/// 空闲窗口计数：连续 IDLE_WINDOW×2 无消息（含 pong）判死退出，触发重连。
async fn run_read(state: &ConnState, mut read: WsRead) {
    let mut idle_rounds = 0u32;
    loop {
        let msg = match tokio::time::timeout(IDLE_WINDOW, read.next()).await {
            Err(_) => {
                idle_rounds += 1;
                if idle_rounds >= 2 {
                    return; // keepalive 的 ping 也没唤起响应：连接判死
                }
                continue;
            }
            Ok(None) | Ok(Some(Err(_))) => return,
            Ok(Some(Ok(m))) => m,
        };
        idle_rounds = 0;

        let text = match msg {
            WsMessage::Text(t) => t,
            WsMessage::Close(_) => return,
            _ => continue,
        };
        let v: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => continue,
        };
        // 响应：有 id 且无 method
        if let Some(id) = v.get("id").and_then(|i| i.as_u64()) {
            if v.get("method").is_none()
                && let Some(tx) = state.pending.lock().await.remove(&id) {
                    if let Some(err) = v.get("error").and_then(|e| e.get("message")).and_then(|m| m.as_str()) {
                        let _ = tx.send(Err(err.to_string()));
                    } else {
                        let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                    }
                }
        }
        // notification：有 method
        else if let Some(method) = v.get("method").and_then(|m| m.as_str())
            && let Some(params) = v.get("params") {
                // daemon 广播所有会话的事件，TUI 单会话视角按 focus 过滤。
                // agent.error 是 chat 启动失败的异步通知（rpc 本身已返回 ok，
                // 不消费它会永久卡在等待态）
                let focused = |session: Option<&str>| match session {
                    Some(r) => state.focus.read().map(|f| f.as_deref() == Some(r)).unwrap_or(false),
                    None => false,
                };
                if method == "agent.event"
                    && let Ok(n) = serde_json::from_value::<AgentEventNotification>(params.clone())
                    && focused(Some(&n.session_id)) {
                    // 按 agent_id 分流：主 agent（None）进主对话流，
                    // 子 agent（Some）进观察流（不污染主对话）
                    let AgentEventNotification { agent_id, event, .. } = n;
                    match agent_id {
                        Some(id) => { let _ = state.sub_events_tx.send((id, event)); }
                        None => { let _ = state.events_tx.send(event); }
                    }
                } else if method == "agent.error"
                    && focused(params.get("session_id").and_then(|r| r.as_str()))
                    && let Some(msg) = params.get("error").and_then(|e| e.as_str()) {
                    let _ = state.events_tx.send(AgentEvent::Error { message: msg.to_string() });
                }
            }
    }
}

/// keepalive：每 IDLE_WINDOW 发 ping（服务端协议层自动回 pong，读循环借此
/// 保持空闲窗口内有流量）。发送失败/超时只跳过本帧继续循环——断线时写半边
/// 已死属预期，重连后 supervise 换上新 write 即恢复；若在此退出，重连后的
/// 连接再无 ping，空闲判死逻辑会把健康连接反复踢进重连循环。
async fn keepalive(state: Arc<ConnState>) {
    let mut tick = tokio::time::interval(IDLE_WINDOW);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let mut write = state.write.lock().await;
        if let Some(w) = write.as_mut() {
            let _ = tokio::time::timeout(SEND_TIMEOUT, w.send(WsMessage::Ping(Vec::new().into()))).await;
        }
    }
}

#[async_trait]
impl DaemonApi for AgentClient {
    // ─── agent 业务 ──────────────────────────────────────────

    async fn create_session(&self, opts: Option<CreateSessionRequest>) -> Result<String, String> {
        let params = opts.map(|o| {
            json!({
                "model": o.model,
                "temperature": o.temperature,
                "system_prompt": o.system_prompt,
                "working_dir": o.working_dir,
                "allowed_tools": o.allowed_tools,
            })
        });
        let r = self
            .rpc::<Value>("sessions.create", params.unwrap_or(Value::Null))
            .await?;
        r["session_id"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| format!("create_session 响应缺 session_id: {r}"))
    }

    /// 发消息并订阅流式事件。先订阅再 rpc（避免漏事件）；focus 同步切到
    /// 目标会话（daemon 广播全会话事件，转发层按 focus 过滤）。
    async fn start_chat(
        &self,
        session_id: &str,
        message: &str,
        request_id: &str,
        attachments: Vec<String>,
    ) -> Result<broadcast::Receiver<AgentEvent>, String> {
        *self.state.focus.write().expect("focus lock poisoned") = Some(session_id.to_string());
        let rx = self.subscribe_events();
        self.rpc::<Value>(
            "session.send",
            json!({
                "session_id": session_id,
                "message": message,
                "request_id": request_id,
                "attachments": attachments,
            }),
        )
        .await?;
        Ok(rx)
    }

    async fn resolve_permission(
        &self,
        session_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            "session.resolve_permission",
            json!({ "session_id": session_id, "decision": decision }),
        )
        .await
        .map(|_| ())
    }

    async fn resolve_question(
        &self,
        session_id: &str,
        answers: Option<Vec<usize>>,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            "session.resolve_question",
            json!({ "session_id": session_id, "answers": answers }),
        )
        .await
        .map(|_| ())
    }

    async fn list_snapshots(
        &self,
        session_id: &str,
    ) -> Result<Vec<(String, String, Vec<String>)>, String> {
        let v = self
            .rpc::<Value>("session.snapshots", json!({ "session_id": session_id }))
            .await?;
        let mut out = Vec::new();
        if let Some(items) = v.get("snapshots").and_then(Value::as_array) {
            for it in items {
                let id = it.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                let created = it
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let files = it
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|fs| {
                        fs.iter()
                            .filter_map(|f| f.get("path").and_then(Value::as_str).map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                out.push((id, created, files));
            }
        }
        Ok(out)
    }

    async fn rewind_to_snapshot(&self, session_id: &str, point: &str) -> Result<usize, String> {
        let v = self
            .rpc::<Value>(
                "session.rewind",
                json!({ "session_id": session_id, "point": point }),
            )
            .await?;
        Ok(v.get("restored").and_then(Value::as_u64).unwrap_or(0) as usize)
    }

    async fn search_history(&self, session_id: &str, query: &str) -> Result<Vec<String>, String> {
        let v = self
            .rpc::<Value>(
                "sessions.search",
                json!({ "session_id": session_id, "query": query }),
            )
            .await?;
        Ok(v.get("hits")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default())
    }

    async fn terminate_task(&self, session_id: &str, task_id: &str) -> Result<bool, String> {
        let v = self
            .rpc::<Value>(
                "session.task_terminate",
                json!({ "session_id": session_id, "task_id": task_id }),
            )
            .await?;
        Ok(v.get("stopped").and_then(Value::as_bool).unwrap_or(false))
    }

    async fn task_output(&self, session_id: &str, task_id: &str) -> Result<String, String> {
        let v = self
            .rpc::<Value>(
                "session.task_output",
                json!({ "session_id": session_id, "task_id": task_id }),
            )
            .await?;
        Ok(v.get("output").and_then(Value::as_str).unwrap_or_default().to_string())
    }

    async fn abort_session(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<Value>("session.abort", json!({ "session_id": session_id }))
            .await
            .map(|_| ())
    }

    async fn destroy_session(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<Value>("sessions.destroy", json!({ "session_id": session_id }))
            .await
            .map(|_| ())
    }

    async fn list_models(&self) -> Result<Vec<String>, String> {
        let r = self.rpc::<Value>("agent.model.list", Value::Null).await?;
        r["models"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m.as_str().map(String::from)).collect())
            .ok_or_else(|| format!("list_models 响应缺 models: {r}"))
    }

    async fn list_session_summaries(
        &self,
        workspace: Option<&str>,
    ) -> Result<Vec<SessionSummary>, String> {
        let ws = workspace.filter(|w| !w.is_empty());
        let r = self
            .rpc::<Value>("sessions.list", json!({ "workspace": ws }))
            .await?;
        serde_json::from_value(r["sessions"].clone()).map_err(|e| e.to_string())
    }

    /// 取 session 历史（供 /resume 重建消息）。
    async fn get_session(&self, session_id: &str) -> Result<Vec<Message>, String> {
        let r = self
            .rpc::<Value>("sessions.get", json!({ "session_id": session_id }))
            .await?;
        serde_json::from_value(r["messages"].clone()).map_err(|e| e.to_string())
    }

    async fn update_context(
        &self,
        session_id: &str,
        context: &wem_protocol::session::UserContext,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            "session.update_context",
            json!({ "session_id": session_id, "context": context }),
        )
        .await
        .map(|_| ())
    }

    async fn set_session_model(&self, session_id: &str, model: &str) -> Result<(), String> {
        self.rpc::<Value>(
            "sessions.set_model",
            json!({ "session_id": session_id, "model": model }),
        )
        .await
        .map(|_| ())
    }

    async fn stats(&self) -> Result<StatsSnapshot, String> {
        self.rpc::<StatsSnapshot>("agent.stats", Value::Null).await
    }

    async fn server_version(&self) -> Result<String, String> {
        let r = self.rpc::<Value>("server.info", Value::Null).await?;
        r["version"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| format!("server.info 响应缺 version: {r}"))
    }

    async fn read_agent_settings(&self) -> Result<serde_json::Value, String> {
        let r = self.rpc::<Value>("agent.config.read", Value::Null).await?;
        Ok(r["agent"].clone())
    }

    async fn write_agent_settings(&self, agent: &serde_json::Value) -> Result<(), String> {
        self.rpc::<Value>("agent.config.write", json!({ "agent": agent }))
            .await
            .map(|_| ())
    }

    async fn list_provider_models(&self, provider: &serde_json::Value) -> Result<Vec<String>, String> {
        #[derive(serde::Deserialize)]
        struct R { models: Vec<String> }
        let r: R = self
            .rpc::<R>("agent.provider.models", json!({ "provider": provider }))
            .await?;
        Ok(r.models)
    }

    async fn list_permissions(
        &self,
        session_id: &str,
    ) -> Result<Vec<wem_protocol::permission::PermissionRule>, String> {
        #[derive(serde::Deserialize)]
        struct R { rules: Vec<wem_protocol::permission::PermissionRule> }
        let r: R = self
            .rpc::<R>("session.permissions", serde_json::json!({ "session_id": session_id }))
            .await?;
        Ok(r.rules)
    }

    async fn compact(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<serde_json::Value>(
            "session.compact",
            serde_json::json!({ "session_id": session_id }),
        )
        .await
        .map(|_| ())
    }

    // ─── 子 agent 观察 ──────────────────────────────────────

    async fn session_roster(&self, session_id: &str) -> Result<SessionRoster, String> {
        let r = self
            .rpc::<Value>("session.roster", json!({ "session_id": session_id }))
            .await?;
        serde_json::from_value(r["roster"].clone()).map_err(|e| e.to_string())
    }

    async fn agent_log(&self, agent_id: &str, limit: usize) -> Result<Vec<Message>, String> {
        let r = self
            .rpc::<Value>("agent.log", json!({ "agent_id": agent_id, "limit": limit }))
            .await?;
        serde_json::from_value(r["messages"].clone()).map_err(|e| e.to_string())
    }

    async fn cancel_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        self.rpc::<Value>(
            "agent.cancel",
            json!({ "session_id": session_id, "agent_id": agent_id }),
        )
        .await
        .map(|_| ())
    }

    fn subscribe_sub_events(&self) -> broadcast::Receiver<(String, AgentEvent)> {
        self.state.sub_events_tx.subscribe()
    }

    // ─── knowledge 业务（docs 视图）──────────────────────────

    async fn list_documents(&self) -> Result<Vec<Document>, String> {
        let r = self.rpc::<Value>("documents.list", Value::Null).await?;
        serde_json::from_value(r["documents"].clone()).map_err(|e| e.to_string())
    }

    async fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, String> {
        let r = self
            .rpc::<Value>("blocks.list", json!({ "doc_id": doc_id }))
            .await?;
        serde_json::from_value(r["blocks"].clone()).map_err(|e| e.to_string())
    }

    async fn create_document(&self, doc: &Document) -> Result<(), String> {
        self.rpc::<Value>("documents.create", serde_json::to_value(doc).map_err(|e| e.to_string())?)
            .await
            .map(|_| ())
    }

    async fn delete_document(&self, doc_id: &str) -> Result<(), String> {
        self.rpc::<Value>("documents.delete", json!({ "id": doc_id }))
            .await
            .map(|_| ())
    }

    async fn replace_doc_blocks(&self, doc_id: &str, blocks: &[Block]) -> Result<(), String> {
        self.rpc::<Value>(
            "blocks.replace_all",
            json!({ "doc_id": doc_id, "blocks": blocks }),
        )
        .await
        .map(|_| ())
    }
}
