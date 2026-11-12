//! AgentClient — CLI 连 daemon 的 WebSocket JSON-RPC 客户端
//!
//! CLI（wem-tui）走这里连 daemon 的 /ws，不再进程内直连 wem-core。
//! 与桌面端（wem-web 的 ws.ts）走同一条协议，共享同一个 daemon 的运行态。
//!
//! 结构：
//! - 通用 AgentClient::rpc：发 JSON-RPC 请求，按 id 匹配响应
//! - AgentClient::subscribe_events：订阅 agent.event notification（转成 broadcast）
//! - 业务方法：agent（session/chat/model/stats）
//!
//! 事件流：后端 agent.chat 立即返回 ok，随后每个 AgentEvent 通过 agent.event
//! notification 推送，这里转成 broadcast::Sender<AgentEvent>，App 的 agent_rx 逻辑复用。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::daemon_api::DaemonApi;
use wem_protocol::event::{AgentEvent, AgentEventNotification};
use wem_protocol::message::Message;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::{
    CreateSessionRequest, RewindPointsResponse, SessionContent, SessionRoster,
    SessionRosterNotification, SessionSummary, SessionView,
};
use wem_protocol::stats::StatsSnapshot;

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
    /// session.roster 推送 → broadcast（执行单元条数据源）
    roster_tx: broadcast::Sender<(String, SessionRoster)>,
    /// 当前观察的会话（daemon 广播所有会话的事件，TUI 单会话视角按此过滤；
    /// start_chat 发起时设置。同步锁：读路径在 async 读 task 里但无 await）
    focus: std::sync::RwLock<Option<String>>,
    focus_tx: mpsc::UnboundedSender<FocusCommand>,
    /// 连接健康标志（header 状态点数据源）
    connected: AtomicBool,
}

struct FocusCommand {
    session_id: Option<String>,
    written: Option<oneshot::Sender<()>>,
}

#[derive(Clone)]
pub struct AgentClient {
    state: Arc<ConnState>,
}

impl AgentClient {
    /// 连 daemon 的 /ws，启动监督循环（读分发 + 断线重连 + keepalive）。
    pub async fn connect(url: &str) -> Result<Self, String> {
        let (ws, _) = connect_async(url).await.map_err(|e| e.to_string())?;
        let (write, read) = ws.split();

        let (focus_tx, focus_rx) = mpsc::unbounded_channel();
        let state = Arc::new(ConnState {
            url: url.to_string(),
            write: Arc::new(Mutex::new(Some(write))),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            events_tx: broadcast::channel::<AgentEvent>(256).0,
            sub_events_tx: broadcast::channel::<(String, AgentEvent)>(256).0,
            roster_tx: broadcast::channel::<(String, SessionRoster)>(64).0,
            focus: std::sync::RwLock::new(None),
            focus_tx,
            connected: AtomicBool::new(true),
        });

        tokio::spawn(supervise(state.clone(), read));
        tokio::spawn(keepalive(state.clone()));
        tokio::spawn(focus_worker(state.clone(), focus_rx));

        Ok(Self { state })
    }

    /// 发 JSON-RPC 请求，返回反序列化后的结果。
    async fn rpc<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, String> {
        let id = self.state.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.state.pending.lock().await.insert(id, tx);

        let req = wem_protocol::jsonrpc::Request::new(
            wem_protocol::jsonrpc::Id::Num(id as i64),
            method,
            params,
        );
        {
            let mut write = self.state.write.lock().await;
            let Some(w) = write.as_mut() else {
                self.state.pending.lock().await.remove(&id);
                return Err("未连接 daemon（重连中）".to_string());
            };
            // 发送同样受 SEND_TIMEOUT 保护：写锁是全局串行点，一个卡死的
            // 发送会冻结所有后续 rpc（见 keepalive 注释）
            match tokio::time::timeout(
                SEND_TIMEOUT,
                w.send(WsMessage::Text(
                    serde_json::to_string(&req).unwrap_or_default().into(),
                )),
            )
            .await
            {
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

        // 响应等待也要超时：daemon 侧某个 handler 卡住时不能把调用方永久
        // 挂起。TUI 后台总线据此把慢请求收敛为一条迟到错误，UI 线程照常响应
        const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
        match tokio::time::timeout(RESPONSE_TIMEOUT, rx).await {
            Ok(Ok(Ok(v))) => serde_json::from_value(v).map_err(|e| e.to_string()),
            Ok(Ok(Err(e))) => Err(e),
            Ok(Err(_)) => Err("rpc 通道关闭".to_string()),
            Err(_) => {
                self.state.pending.lock().await.remove(&id);
                Err(format!(
                    "请求超时（{}s）：{method}",
                    RESPONSE_TIMEOUT.as_secs()
                ))
            }
        }
    }

    /// 订阅 agent 事件流（broadcast::Receiver，App 的 agent_rx 用）。
    pub fn subscribe_events(&self) -> broadcast::Receiver<AgentEvent> {
        self.state.events_tx.subscribe()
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
                let focus = state
                    .focus
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let _ = state.focus_tx.send(FocusCommand {
                    session_id: focus,
                    written: None,
                });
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
        let mut v: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => continue,
        };
        // 响应：有 id 且无 method
        if let Some(id) = v.get("id").and_then(|i| i.as_u64()) {
            if v.get("method").is_none()
                && let Some(tx) = state.pending.lock().await.remove(&id)
            {
                if let Some(err) = v
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                {
                    let _ = tx.send(Err(err.to_string()));
                } else {
                    let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                }
            }
        }
        // notification：有 method。params 先 take（拿到 owned 值，借用随即
        // 结束），method 再取 &str——它只和几个字面量比较，热路径上每条通知
        // 都新建一个 String 是白给
        else if let Some(params) = v.get_mut("params").map(serde_json::Value::take)
            && let Some(method) = v.get("method").and_then(|m| m.as_str())
        {
            // daemon 广播所有会话的事件，TUI 单会话视角按 focus 过滤。
            // agent.error 是 chat 启动失败的异步通知（rpc 本身已返回 ok，
            // 不消费它会永久卡在等待态）
            let focused = |session: Option<&str>| match session {
                Some(r) => {
                    state
                        .focus
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_deref()
                        == Some(r)
                }
                None => false,
            };
            // error 分支放最前：后面 agent.event 会 move 掉 params
            if method == wem_protocol::rpc::notifications::AGENT_ERROR
                && focused(params.get("session_id").and_then(|r| r.as_str()))
                && let Some(msg) = params.get("error").and_then(|e| e.as_str())
            {
                let _ = state.events_tx.send(AgentEvent::Error {
                    message: msg.to_string(),
                });
            } else if method == wem_protocol::rpc::notifications::SESSION_ROSTER
                && let Ok(n) = serde_json::from_value::<SessionRosterNotification>(params.clone())
                && focused(Some(&n.session_id))
            {
                // roster 推送：执行单元条数据源（直接替换式消费；低频，
                // clone 无碍）
                let _ = state.roster_tx.send((n.session_id, n.roster));
            } else if method == wem_protocol::rpc::notifications::AGENT_EVENT
                && let Ok(n) = serde_json::from_value::<AgentEventNotification>(params)
                && focused(Some(&n.session_id))
            {
                // 按 agent_id 分流：主 agent（None）进主对话流，
                // 子 agent（Some）进观察流（不污染主对话）。此分支放
                // 链尾并 move params——流式热路径上唯一能免掉深拷贝的
                let AgentEventNotification {
                    agent_id, event, ..
                } = n;
                match agent_id {
                    Some(id) => {
                        let _ = state.sub_events_tx.send((id, event));
                    }
                    None => {
                        let _ = state.events_tx.send(event);
                    }
                }
            }
        }
    }
}

/// 单写者同步 focus，保证 watch/unwatch 与后续业务 RPC 的发送顺序。
async fn focus_worker(state: Arc<ConnState>, mut commands: mpsc::UnboundedReceiver<FocusCommand>) {
    while let Some(command) = commands.recv().await {
        let id = state.next_id.fetch_add(1, Ordering::Relaxed);
        let request = match command.session_id.as_deref() {
            Some(session_id) => wem_protocol::jsonrpc::Request::new(
                wem_protocol::jsonrpc::Id::Num(id as i64),
                wem_protocol::rpc::methods::SESSION_WATCH,
                json!({ "session_id": session_id }),
            ),
            None => wem_protocol::jsonrpc::Request::new(
                wem_protocol::jsonrpc::Id::Num(id as i64),
                wem_protocol::rpc::methods::SESSION_UNWATCH,
                Value::Null,
            ),
        };
        if let Ok(text) = serde_json::to_string(&request) {
            let mut write = state.write.lock().await;
            if let Some(sink) = write.as_mut() {
                let _ = tokio::time::timeout(SEND_TIMEOUT, sink.send(WsMessage::Text(text.into())))
                    .await;
            }
        }
        if let Some(written) = command.written {
            let _ = written.send(());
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
            let _ = tokio::time::timeout(SEND_TIMEOUT, w.send(WsMessage::Ping(Vec::new().into())))
                .await;
        }
    }
}

#[async_trait]
impl DaemonApi for AgentClient {
    // ─── 连接态 ─────────────────────────────────────────────

    fn connected(&self) -> bool {
        // 覆盖 trait 默认（内存替身恒 true）——WS 实现反映断线重连状态
        self.state.connected.load(Ordering::Relaxed)
    }

    fn set_focus(&self, session_id: &str) {
        *self.state.focus.write().unwrap_or_else(|e| e.into_inner()) = Some(session_id.to_string());
        let _ = self.state.focus_tx.send(FocusCommand {
            session_id: Some(session_id.to_string()),
            written: None,
        });
    }

    fn clear_focus(&self) {
        *self.state.focus.write().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = self.state.focus_tx.send(FocusCommand {
            session_id: None,
            written: None,
        });
    }

    // ─── agent 业务 ──────────────────────────────────────────

    async fn create_session(&self, opts: Option<CreateSessionRequest>) -> Result<String, String> {
        // 直接序列化协议类型：手拼 JSON 只映射 5 个字段，global/thinking
        // 会被静默丢弃（daemon 整包 decode，不报错但悄悄变成普通会话）
        let params = match opts {
            Some(o) => serde_json::to_value(&o).map_err(|e| e.to_string())?,
            // 空对象而不是 null：daemon 侧 decode 的是结构体，null 解不出来
            //（字段级 serde(default) 只认「字段缺省」，不认整个参数是 null）
            None => serde_json::json!({}),
        };
        // 建会话属生命周期组（sessions.*）：写成 session.create 会被 daemon
        // 判「未知 method」，而调用方 unwrap_or_default 把它变成空会话 id——
        // 一整轮都在对着空 id 报「未找到: session」。方法名的唯一来源见
        // wem_protocol::rpc::methods
        let v = self
            .rpc::<Value>(wem_protocol::rpc::methods::SESSIONS_CREATE, params)
            .await?;
        Ok(v.get("session_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    async fn start_chat(
        &self,
        session_id: &str,
        message: &str,
        request_id: &str,
        attachments: Vec<String>,
    ) -> Result<broadcast::Receiver<AgentEvent>, String> {
        *self.state.focus.write().unwrap_or_else(|e| e.into_inner()) = Some(session_id.to_string());
        let (written_tx, written_rx) = oneshot::channel();
        self.state
            .focus_tx
            .send(FocusCommand {
                session_id: Some(session_id.to_string()),
                written: Some(written_tx),
            })
            .map_err(|_| "focus 通道已关闭".to_string())?;
        written_rx
            .await
            .map_err(|_| "focus 写入确认通道已关闭".to_string())?;
        let rx = self.subscribe_events();
        self.rpc::<Value>(
            wem_protocol::rpc::methods::SESSION_SEND,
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

    async fn send_to_sub_agent(
        &self,
        session_id: &str,
        agent_id: &str,
        message: &str,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::SESSION_SEND_TO_SUB_AGENT,
            json!({ "session_id": session_id, "agent_id": agent_id, "message": message }),
        )
        .await
        .map(|_| ())
    }

    async fn resolve_permission(
        &self,
        session_id: &str,
        approval_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::SESSION_RESOLVE_PERMISSION,
            json!({
                "session_id": session_id,
                "approval_id": approval_id,
                "decision": decision,
            }),
        )
        .await
        .map(|_| ())
    }

    async fn resolve_question(
        &self,
        session_id: &str,
        answers: Option<Vec<wem_protocol::event::QuestionAnswer>>,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::SESSION_RESOLVE_QUESTION,
            json!({ "session_id": session_id, "answers": answers }),
        )
        .await
        .map(|_| ())
    }

    async fn list_rewind_points(
        &self,
        session_id: &str,
    ) -> Result<Vec<wem_protocol::session::RewindPoint>, String> {
        let response = self
            .rpc::<RewindPointsResponse>(
                wem_protocol::rpc::methods::SESSION_REWIND_POINTS,
                json!({ "session_id": session_id }),
            )
            .await?;
        Ok(response.points)
    }

    async fn rewind_conversation(
        &self,
        session_id: &str,
        point_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::SESSION_REWIND_CONVERSATION,
            json!({
                "session_id": session_id,
                "point_id": point_id,
                "reason": reason,
            }),
        )
        .await
        .map(|_| ())
    }

    async fn search_history(&self, session_id: &str, query: &str) -> Result<Vec<String>, String> {
        let v = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::SESSION_SEARCH,
                json!({ "session_id": session_id, "query": query }),
            )
            .await?;
        Ok(v.get("hits")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn terminate_task(&self, session_id: &str, task_id: &str) -> Result<bool, String> {
        let v = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::SESSION_TASK_TERMINATE,
                json!({ "session_id": session_id, "task_id": task_id }),
            )
            .await?;
        Ok(v.get("stopped").and_then(Value::as_bool).unwrap_or(false))
    }

    async fn clear_session(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<serde_json::Value>(
            wem_protocol::rpc::methods::SESSION_CLEAR,
            serde_json::json!({ "session_id": session_id }),
        )
        .await?;
        Ok(())
    }

    async fn dequeue_input(&self, session_id: &str, id: &str) -> Result<String, String> {
        let v = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::SESSION_DEQUEUE,
                json!({ "session_id": session_id, "id": id }),
            )
            .await?;
        Ok(v.get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    async fn task_output(
        &self,
        session_id: &str,
        task_id: &str,
        offset: Option<usize>,
    ) -> Result<String, String> {
        let v = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::SESSION_TASK_OUTPUT,
                json!({ "session_id": session_id, "task_id": task_id, "offset": offset }),
            )
            .await?;
        Ok(v.get("output")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    async fn abort_session(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::SESSION_ABORT,
            json!({ "session_id": session_id }),
        )
        .await
        .map(|_| ())
    }

    async fn destroy_session(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::SESSIONS_DESTROY,
            json!({ "session_id": session_id }),
        )
        .await
        .map(|_| ())
    }

    async fn list_models(&self) -> Result<Vec<String>, String> {
        let r = self
            .rpc::<Value>(wem_protocol::rpc::methods::AGENT_MODEL_LIST, Value::Null)
            .await?;
        r["models"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.as_str().map(String::from))
                    .collect()
            })
            .ok_or_else(|| format!("list_models 响应缺 models: {r}"))
    }

    async fn list_session_summaries(
        &self,
        workspace: Option<&str>,
    ) -> Result<Vec<SessionSummary>, String> {
        let ws = workspace.filter(|w| !w.is_empty());
        let r = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::SESSIONS_LIST,
                json!({ "workspace": ws }),
            )
            .await?;
        serde_json::from_value(r["sessions"].clone()).map_err(|e| e.to_string())
    }

    /// 取会话内容（消息投影 + 配置；进入会话时重建消息并还原模型）。
    async fn get_session(&self, session_id: &str) -> Result<SessionContent, String> {
        let r = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::SESSIONS_GET,
                json!({ "session_id": session_id }),
            )
            .await?;
        serde_json::from_value(r).map_err(|e| e.to_string())
    }

    async fn session_view(&self, session_id: &str) -> Result<SessionView, String> {
        let r = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::SESSION_VIEW,
                json!({ "session_id": session_id }),
            )
            .await?;
        serde_json::from_value(r).map_err(|e| e.to_string())
    }

    async fn unload_session(&self, session_id: &str) -> Result<bool, String> {
        let r = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::SESSIONS_UNLOAD,
                json!({ "session_id": session_id }),
            )
            .await?;
        Ok(r["ok"].as_bool().unwrap_or(false))
    }

    async fn update_context(
        &self,
        session_id: &str,
        context: &wem_protocol::session::UserContext,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::SESSION_UPDATE_CONTEXT,
            json!({ "session_id": session_id, "context": context }),
        )
        .await
        .map(|_| ())
    }

    async fn set_session_model(&self, session_id: &str, model: &str) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::SESSIONS_SET_MODEL,
            json!({ "session_id": session_id, "model": model }),
        )
        .await
        .map(|_| ())
    }

    async fn stats(&self) -> Result<StatsSnapshot, String> {
        self.rpc::<StatsSnapshot>(wem_protocol::rpc::methods::AGENT_STATS, Value::Null)
            .await
    }

    async fn workspace_info(
        &self,
        dir: &str,
    ) -> Result<wem_protocol::project::WorkspaceInfo, String> {
        self.rpc::<wem_protocol::project::WorkspaceInfo>(
            wem_protocol::rpc::methods::WORKSPACE_INFO,
            serde_json::json!({ "dir": dir }),
        )
        .await
    }

    async fn server_version(&self) -> Result<String, String> {
        let r = self
            .rpc::<Value>(wem_protocol::rpc::methods::SERVER_INFO, Value::Null)
            .await?;
        r["version"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| format!("server.info 响应缺 version: {r}"))
    }

    async fn read_agent_settings(&self) -> Result<serde_json::Value, String> {
        let r = self
            .rpc::<Value>(wem_protocol::rpc::methods::AGENT_CONFIG_READ, Value::Null)
            .await?;
        Ok(r["agent"].clone())
    }

    async fn write_agent_settings(&self, agent: &serde_json::Value) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::AGENT_CONFIG_WRITE,
            json!({ "agent": agent }),
        )
        .await
        .map(|_| ())
    }

    async fn list_provider_models(
        &self,
        provider: &serde_json::Value,
    ) -> Result<Vec<String>, String> {
        #[derive(serde::Deserialize)]
        struct R {
            models: Vec<String>,
        }
        let r: R = self
            .rpc::<R>(
                wem_protocol::rpc::methods::AGENT_PROVIDER_MODELS,
                json!({ "provider": provider }),
            )
            .await?;
        Ok(r.models)
    }

    async fn list_permissions(
        &self,
        session_id: &str,
    ) -> Result<Vec<wem_protocol::permission::PermissionRule>, String> {
        #[derive(serde::Deserialize)]
        struct R {
            rules: Vec<wem_protocol::permission::PermissionRule>,
        }
        let r: R = self
            .rpc::<R>(
                wem_protocol::rpc::methods::SESSION_PERMISSIONS,
                serde_json::json!({ "session_id": session_id }),
            )
            .await?;
        Ok(r.rules)
    }

    async fn compact(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<serde_json::Value>(
            wem_protocol::rpc::methods::SESSION_COMPACT,
            serde_json::json!({ "session_id": session_id }),
        )
        .await
        .map(|_| ())
    }

    // ─── 子 agent 观察 ──────────────────────────────────────

    async fn session_roster(&self, session_id: &str) -> Result<SessionRoster, String> {
        let r = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::SESSION_ROSTER,
                json!({ "session_id": session_id }),
            )
            .await?;
        serde_json::from_value(r["roster"].clone()).map_err(|e| e.to_string())
    }

    async fn agent_log(&self, agent_id: &str, limit: usize) -> Result<Vec<Message>, String> {
        let r = self
            .rpc::<Value>(
                wem_protocol::rpc::methods::AGENT_LOG,
                json!({ "agent_id": agent_id, "limit": limit }),
            )
            .await?;
        serde_json::from_value(r["messages"].clone()).map_err(|e| e.to_string())
    }

    async fn cancel_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::rpc::methods::AGENT_CANCEL,
            json!({ "session_id": session_id, "agent_id": agent_id }),
        )
        .await
        .map(|_| ())
    }

    fn subscribe_sub_events(&self) -> broadcast::Receiver<(String, AgentEvent)> {
        self.state.sub_events_tx.subscribe()
    }

    fn subscribe_roster(&self) -> broadcast::Receiver<(String, SessionRoster)> {
        self.state.roster_tx.subscribe()
    }
}
