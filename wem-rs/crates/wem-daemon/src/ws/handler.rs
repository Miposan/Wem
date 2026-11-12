//! WS 连接处理 —— /ws 入口、消息循环、method 总路由与应答辅助
//!
//! 【数据流】客户端连上 → ws_handler upgrade → handle_socket 消息循环
//! （split 出 sink 共享给推送 task）→ 每条文本按 JSON-RPC 解析 → dispatch
//! 按 method 前缀路由到 agent_rpc / knowledge_rpc → 应答/错误映射。
//!
//! 并发收发：axum 0.8 的 WebSocket 是 Stream + Sink，用 split 拆成
//! sink（推送）+ stream（收请求），sink 用 Arc<Mutex> 共享给 agent.chat 推送 task。

use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use dashmap::DashMap;
use futures::sink::SinkExt;
use futures::stream::{SplitSink, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast};
use tokio_util::sync::CancellationToken;

use wem_core::agent::SessionManager;
use wem_core::error::AppError;
use wem_core::knowledge::storage::SqliteStore;
use wem_protocol::event::{AgentEvent, AgentEventNotification};
use wem_protocol::session::SessionRosterNotification;

use super::{agent_rpc, audio_rpc, knowledge_rpc};
use crate::DaemonState;
use wem_protocol::jsonrpc::{Id, NotificationRef, Request, Response};

/// 推送端类型（split 出来的 sink 半边，Arc<Mutex> 共享给推送 task）。
/// pub：server.rs 需要创建 Arc<DashMap<usize, WsSink>> 传给 store 广播器。
pub type WsSink = Arc<Mutex<SplitSink<WebSocket, Message>>>;

#[derive(Clone)]
enum SessionWatch {
    All,
    None,
    Session(String),
}

impl SessionWatch {
    fn matches(&self, session_id: &str) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Session(watched) => watched == session_id,
        }
    }
}

/// /ws 共享状态：agent runtime + knowledge 主存储（SQLite）+ 活跃连接注册表
#[derive(Clone)]
pub struct WsState {
    pub daemon: Arc<DaemonState>,
    /// 知识库主存储（SQLite，权威数据源）
    pub store: Arc<SqliteStore>,
    pub connections: Arc<DashMap<usize, WsSink>>,
    pub next_conn_id: Arc<AtomicUsize>,
    /// 用户设置持久化（settings.get/set RPC；settings.json 在数据目录）
    pub settings: crate::settings::SettingsState,
    /// 名册变化广播：**算一次**（daemon 侧单一订阅者）后发给各连接。
    /// 此前每个连接各自订阅变更、各自重算整份 roster——M 个连接就是 M 倍
    /// 重复计算（锁主 agent runtime + 遍历成员表 + 克隆排序）
    pub roster_tx: broadcast::Sender<(String, wem_protocol::session::SessionRoster)>,
}

// ─── socket 生命周期 ─────────────────────────────────────────────

/// /ws 入口。daemon 只监听 127.0.0.1——回环绑定是访问边界；另校验 Origin：
/// 浏览器发出的握手带自己的 Origin，页面脚本不能把它改成任意值，只允许本机来源；
/// 无 Origin 的 TUI / VSCode 扩展宿主等本机 Node 客户端放行。Electron 生产页
/// 由主进程把固定 /ws 的握手规范化成回环 HTTP 后再交给这里校验。
/// 挡的是「本机恶意网页连回环端口借 agent 执行命令」——WebSocket 不受同源限制
pub async fn ws_handler(
    ws: WebSocketUpgrade,
    headers: axum::http::HeaderMap,
    State(state): State<WsState>,
) -> axum::response::Response {
    if let Some(value) = headers.get(axum::http::header::ORIGIN) {
        let origin = value.to_str().unwrap_or("<invalid>");
        if value.to_str().is_err() || !origin_allowed(origin) {
            tracing::warn!(%origin, "WS 握手被拒：非本机来源");
            return axum::response::Response::builder()
                .status(axum::http::StatusCode::FORBIDDEN)
                .body(axum::body::Body::from("origin not allowed"))
                .unwrap_or_else(|_| axum::response::Response::new(axum::body::Body::empty()));
        }
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

/// 允许的浏览器来源：仅结构化为回环 host 的 http(s)。
/// Electron 生产页的 file:// 由主进程规范化；VSCode webview 不直连 daemon。
fn origin_allowed(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(host)) => host.is_loopback(),
        Some(url::Host::Ipv6(host)) => host.is_loopback(),
        _ => false,
    }
}

/// 消息循环：split 出 sink 和 stream，sink 共享给推送 task。
/// 每连接一个 agent 事件转发任务（订阅 hub 全局事件流 → 本连接 sink），
/// 推送与发起连接解耦：断线重连后新连接自动接上流。
async fn handle_socket(socket: WebSocket, state: WsState) {
    let (sink, mut stream) = socket.split();
    let sink: WsSink = Arc::new(Mutex::new(sink));
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    state.connections.insert(conn_id, sink.clone());

    let closed = CancellationToken::new();
    let watch = Arc::new(RwLock::new(SessionWatch::All));
    tokio::spawn(forward_agent_events(
        state.daemon.session_manager.subscribe_all_events(),
        sink.clone(),
        watch.clone(),
        closed.clone(),
    ));
    tokio::spawn(forward_roster_changes(
        state.roster_tx.subscribe(),
        sink.clone(),
        watch.clone(),
        closed.clone(),
    ));

    while let Some(msg) = stream.next().await {
        match msg {
            Ok(Message::Text(t)) => handle_text(&t, &state, &sink, &watch).await,
            Ok(Message::Close(_)) | Err(_) => break,
            _ => continue,
        }
    }
    closed.cancel();
    state.connections.remove(&conn_id);
}

/// agent 事件转发任务：全局事件流 → 本连接的 agent.event notification。
/// lagged 只丢自己（消费太慢），不拖累其他连接；连接关闭（token）或
/// sink 写死时退出。
async fn forward_agent_events(
    mut events: broadcast::Receiver<(String, Option<String>, AgentEvent)>,
    sink: WsSink,
    watch: Arc<RwLock<SessionWatch>>,
    closed: CancellationToken,
) {
    loop {
        tokio::select! {
            received = events.recv() => match received {
                Ok((session_id, agent_id, event)) => {
                    let matches = watch
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .matches(&session_id);
                    if !matches {
                        continue;
                    }
                    let n = AgentEventNotification { session_id, agent_id, event };
                    if notify(&sink, wem_protocol::rpc::notifications::AGENT_EVENT, &n).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            _ = closed.cancelled() => break,
        }
    }
}

/// roster 变化转发任务：把**已算好**的名册推给本连接。名册在 daemon 侧
/// 由单一订阅者算一次（见 spawn_roster_fanout），这里是纯转发——此前每个
/// 连接各自算一遍，M 个连接 M 倍重复
async fn forward_roster_changes(
    mut rosters: broadcast::Receiver<(String, wem_protocol::session::SessionRoster)>,
    sink: WsSink,
    watch: Arc<RwLock<SessionWatch>>,
    closed: CancellationToken,
) {
    loop {
        tokio::select! {
            received = rosters.recv() => match received {
                Ok((session_id, roster)) => {
                    let matches = watch
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .matches(&session_id);
                    if !matches {
                        continue;
                    }
                    let n = SessionRosterNotification { session_id, roster };
                    if notify(
                        &sink,
                        wem_protocol::rpc::notifications::SESSION_ROSTER,
                        &n,
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            _ = closed.cancelled() => break,
        }
    }
}

/// 名册扇出：订阅名册变更，**算一次**，广播给各连接的转发任务。
/// 与 agent 事件同构的处理（事件也是算一次、每连接转发）
pub fn spawn_roster_fanout(
    sessions: Arc<SessionManager>,
    tx: broadcast::Sender<(String, wem_protocol::session::SessionRoster)>,
) {
    let mut changes = sessions.subscribe_roster_changes();
    tokio::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(session_id) => {
                    if let Some(roster) = sessions.session_roster(&session_id).await {
                        let _ = tx.send((session_id, roster));
                    }
                }
                // 变化密集时落后：丢的是中间态（客户端替换式消费，最新一条到达即正确）
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
}

async fn handle_text(
    text: &str,
    state: &WsState,
    sink: &WsSink,
    watch: &Arc<RwLock<SessionWatch>>,
) {
    let req: Request = match serde_json::from_str(text) {
        Ok(r) => r,
        Err(e) => {
            reply(
                sink,
                Response::error(
                    Id::Num(0),
                    wem_protocol::jsonrpc::PARSE_ERROR,
                    format!("JSON 解析失败: {e}"),
                ),
            )
            .await;
            return;
        }
    };
    let resp = if req.method == wem_protocol::rpc::methods::SESSION_WATCH {
        match req
            .params
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            Some(session_id) => {
                *watch.write().unwrap_or_else(|e| e.into_inner()) =
                    SessionWatch::Session(session_id.to_string());
                Response::success(req.id, json!({ "ok": true }))
            }
            None => Response::error(
                req.id,
                wem_protocol::jsonrpc::INVALID_PARAMS,
                "session.watch 需要 session_id".to_string(),
            ),
        }
    } else if req.method == wem_protocol::rpc::methods::SESSION_UNWATCH {
        *watch.write().unwrap_or_else(|e| e.into_inner()) = SessionWatch::None;
        Response::success(req.id, json!({ "ok": true }))
    } else {
        dispatch(&req, state, sink).await
    };
    reply(sink, resp).await;
}

/// 方法名 → 命名空间（唯一的路由判据）。名字一律来自 wem_protocol::rpc::methods：
/// 客户端与 daemon 共用同一份常量，改名不会再各改一半（出过一次：客户端发
/// `session.create`、daemon 只认 `sessions.create`，建会话静默失败）
fn namespace_of(method: &str) -> Option<&'static str> {
    use wem_protocol::rpc::methods as m;
    if method.starts_with(m::SETTINGS_PREFIX) {
        Some("settings")
    } else if method.starts_with(m::AUDIO_PREFIX) {
        Some("audio")
    } else if method.starts_with(m::SESSIONS_PREFIX)
        || method.starts_with(m::SESSION_PREFIX)
        || method.starts_with(m::AGENT_PREFIX)
        || method == m::PROJECTS_LIST
        || method == m::SERVER_INFO
        || method == m::WORKSPACE_INFO
    {
        Some("agent")
    } else if method.starts_with(m::DOCUMENTS_PREFIX) {
        Some("documents")
    } else if method.starts_with(m::BLOCKS_PREFIX) {
        Some("blocks")
    } else {
        None
    }
}

/// method 总路由：按命名空间分派（判据见 namespace_of）
async fn dispatch(req: &Request, state: &WsState, sink: &WsSink) -> Response {
    let id = req.id.clone();
    let result = match namespace_of(&req.method) {
        Some("settings") => crate::settings::handle(
            req.method
                .strip_prefix(wem_protocol::rpc::methods::SETTINGS_PREFIX)
                .unwrap_or(""),
            &req.params,
            &state.settings,
        ),
        Some("audio") => {
            audio_rpc::handle(
                req.method
                    .strip_prefix(wem_protocol::rpc::methods::AUDIO_PREFIX)
                    .unwrap_or(""),
                &req.params,
                &state.daemon,
            )
            .await
        }
        Some("agent") => agent_rpc::handle(&req.method, &req.params, state, sink).await,
        // 传**全名**（与 agent 组一致）：各组内的臂比的是全名常量，
        // 剥前缀再比全名会永远不命中——曾经这么错过一次，documents.* /
        // blocks.* 全部报「未知 method」
        Some("documents") => knowledge_rpc::handle_document(&req.method, &req.params, state).await,
        Some("blocks") => knowledge_rpc::handle_block(&req.method, &req.params, state).await,
        _ => Err(AppError::BadRequest(format!(
            "未知 method: {}（METHOD_NOT_FOUND）",
            req.method
        ))),
    };

    match result {
        Ok(v) => Response::success(id, v),
        Err(e) => app_error_to_response(id, e),
    }
}

// ─── 配置 api_key 打码与还原（agent.config / audio.config 共用）──

/// api_key 打码：非空则换成 *** + 尾 4 位（原文不发给任何客户端）
pub(crate) fn mask_api_key(v: &mut Value) {
    if let Some(k) = v.as_str()
        && !k.is_empty()
    {
        let tail: String = k
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        *v = Value::String(format!("***{tail}"));
    }
}

/// 写回时还原：打码值（*** 开头）换回旧值，空串清掉（表单清空语义）。
/// old_section 是保存前的配置段（agent 或 audio），内部取其 providers
pub(crate) fn restore_api_keys(new_providers: &mut [Value], old_section: &Value) {
    let old_list = old_section.get("providers").and_then(|p| p.as_array());
    for p in new_providers.iter_mut() {
        let Some(id) = p.get("id").and_then(|i| i.as_str()).map(str::to_string) else {
            continue;
        };
        match p.get("api_key").and_then(|k| k.as_str()) {
            Some(k) if wem_protocol::config::is_masked_key(k) => {
                let old_key = old_list
                    .and_then(|arr| {
                        arr.iter()
                            .find(|op| op.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
                    })
                    .and_then(|op| op.get("api_key").cloned())
                    .unwrap_or(Value::Null);
                p["api_key"] = old_key;
            }
            Some("") => {
                p["api_key"] = Value::Null;
            }
            _ => {}
        }
    }
}

// ─── 序列化 / 应答辅助 ──────────────────────────────────────────

pub(crate) fn decode<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, AppError> {
    serde_json::from_value(params.clone())
        .map_err(|e| AppError::BadRequest(format!("参数错误: {e}")))
}

pub(crate) fn to_value<T: serde::Serialize>(v: T) -> Result<Value, AppError> {
    serde_json::to_value(v).map_err(|e| AppError::Internal(format!("序列化失败: {e}")))
}

fn app_error_to_response(id: Id, e: AppError) -> Response {
    let (code, msg) = match &e {
        AppError::BadRequest(m) => (wem_protocol::jsonrpc::INVALID_PARAMS, m.clone()),
        AppError::NotFound(m) => (wem_protocol::jsonrpc::NOT_FOUND, format!("未找到: {m}")),
        AppError::VersionConflict(m) => (
            wem_protocol::jsonrpc::VERSION_CONFLICT,
            format!("版本冲突: {m}"),
        ),
        AppError::CycleReference => (
            wem_protocol::jsonrpc::CYCLE_REFERENCE,
            "循环引用".to_string(),
        ),
        AppError::Internal(m) => (wem_protocol::jsonrpc::INTERNAL_ERROR, m.clone()),
    };
    Response::error(id, code, msg)
}

async fn reply(sink: &WsSink, resp: Response) {
    let text = serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"响应序列化失败"}}"#.to_string()
    });
    let _ = sink.lock().await.send(Message::Text(text.into())).await;
}

pub(crate) async fn notify<T: serde::Serialize>(
    sink: &WsSink,
    method: &str,
    params: &T,
) -> Result<(), axum::Error> {
    // 一次序列化：参数直接内联进通知（此前先 to_value 建 Value 树、再
    // to_string 遍历它——每条通知每连接两遍分配）
    let text = serde_json::to_string(&NotificationRef::new(method, params)).unwrap_or_default();
    sink.lock().await.send(Message::Text(text.into())).await
}

// ─── 流式推送 ────────────────────────────────────────────────────

/// session.send 启动 loop：成功即返回（事件经每连接的转发任务推送）；
/// 启动失败（busy/重复请求等）以 agent.error 通知回发起连接。
pub(crate) async fn push_chat(
    runtime: Arc<SessionManager>,
    session_id: &str,
    message: String,
    request_id: Option<String>,
    delivery: Option<wem_protocol::session::DeliveryMode>,
    attachments: Vec<String>,
    sink: WsSink,
) {
    if let Err(e) = runtime
        .start_chat_stream(session_id, message, request_id, delivery, attachments)
        .await
    {
        // 面向用户的整句文案（不把内部枚举名甩出去）
        let msg = match e {
            wem_core::agent::sessions::StartChatError::SessionNotFound => {
                "会话不存在（可能已被删除）".to_string()
            }
            wem_core::agent::sessions::StartChatError::SessionBusy => {
                "上一轮还在执行，请等它结束或按 Ctrl+C 中断".to_string()
            }
            wem_core::agent::sessions::StartChatError::DuplicateRequestId => {
                "重复的请求（相同 request_id 已处理）".to_string()
            }
            wem_core::agent::sessions::StartChatError::EventLog(error) => {
                format!("对话记录写入失败：{error}")
            }
        };
        let _ = notify(
            &sink,
            wem_protocol::rpc::notifications::AGENT_ERROR,
            &json!({ "session_id": session_id, "error": msg }),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::{namespace_of, origin_allowed};

    /// 协议表里的每个方法名都要能落到一个命名空间：方法名漂移吃过两次
    ///（客户端发 `session.create`／`sessions.search`，daemon 只认
    /// `sessions.create`／`session.search`），症状都是静默失败。名字现在两边
    /// 共用 wem_protocol::rpc::methods，这条测试盯「表里有名字、daemon 没路由」
    #[test]
    fn every_protocol_method_has_a_namespace() {
        for m in wem_protocol::rpc::methods::ALL {
            assert!(namespace_of(m).is_some(), "没有路由归属: {m}");
        }
        assert!(
            namespace_of("nonsense.method").is_none(),
            "无关方法不该被路由"
        );
    }

    /// Origin 只放行结构化解析后的回环 http(s) host。
    #[test]
    fn origin_gate() {
        assert!(origin_allowed("http://localhost:5173"));
        assert!(origin_allowed("http://127.0.0.1:8080"));
        assert!(origin_allowed("https://[::1]:6809"));
        assert!(origin_allowed("http://127.0.0.2:6809"));
        assert!(!origin_allowed("file://"));
        assert!(!origin_allowed("vscode-webview://abc"));
        assert!(!origin_allowed("https://localhost.evil.com"));
        assert!(!origin_allowed("https://evil.com"));
        assert!(!origin_allowed("http://192.168.1.10:6809"));
    }
}
