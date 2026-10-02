//! WS 连接处理 —— /ws 入口、消息循环、method 总路由与应答辅助
//!
//! 【数据流】客户端连上 → ws_handler upgrade → handle_socket 消息循环
//! （split 出 sink 共享给推送 task）→ 每条文本按 JSON-RPC 解析 → dispatch
//! 按 method 前缀路由到 agent_rpc / knowledge_rpc → 应答/错误映射。
//!
//! 并发收发：axum 0.8 的 WebSocket 是 Stream + Sink，用 split 拆成
//! sink（推送）+ stream（收请求），sink 用 Arc<Mutex> 共享给 agent.chat 推送 task。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use dashmap::DashMap;
use futures::sink::SinkExt;
use futures::stream::{SplitSink, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{broadcast, Mutex};
use tokio_util::sync::CancellationToken;

use wem_core::agent::SessionManager;
use wem_core::error::AppError;
use wem_core::knowledge::storage::SqliteStore;
use wem_protocol::event::{AgentEvent, AgentEventNotification};
use wem_protocol::session::SessionRosterNotification;

use wem_protocol::jsonrpc::{Id, Notification, Request, Response};
use super::{agent_rpc, audio_rpc, knowledge_rpc};
use crate::DaemonState;

/// 推送端类型（split 出来的 sink 半边，Arc<Mutex> 共享给推送 task）。
/// pub：server.rs 需要创建 Arc<DashMap<usize, WsSink>> 传给 store 广播器。
pub type WsSink = Arc<Mutex<SplitSink<WebSocket, Message>>>;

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
}

// ─── socket 生命周期 ─────────────────────────────────────────────

/// /ws 入口。daemon 只监听 127.0.0.1——回环绑定是访问边界；另校验 Origin：
/// 浏览器发出的握手带 Origin（且可被网页伪造成任意值），只允许本机来源；
/// 无 Origin 的（TUI / Electron 宿主 / VSCode 宿主等非浏览器客户端）放行。
/// 挡的是「本机恶意网页连回环端口借 agent 执行命令」——WebSocket 不受同源限制
pub async fn ws_handler(
    ws: WebSocketUpgrade,
    headers: axum::http::HeaderMap,
    State(state): State<WsState>,
) -> axum::response::Response {
    if let Some(origin) = headers.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok())
        && !origin_allowed(origin)
    {
        tracing::warn!(%origin, "WS 握手被拒：非本机来源");
        return axum::response::Response::builder()
            .status(axum::http::StatusCode::FORBIDDEN)
            .body(axum::body::Body::from("origin not allowed"))
            .unwrap_or_else(|_| axum::response::Response::new(axum::body::Body::empty()));
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

/// 允许的浏览器来源：本机 http(s)（桌面端 dev / loadFile 的 file:// 与 ://localhost）、
/// VSCode webview 的 vscode-webview://（将来 webview 直连时的白名单位）
fn origin_allowed(origin: &str) -> bool {
    let o = origin.to_ascii_lowercase();
    o == "file://"
        || o.starts_with("file:///")
        || o.starts_with("vscode-webview://")
        || o.starts_with("http://localhost")
        || o.starts_with("http://127.0.0.1")
        || o.starts_with("https://localhost")
        || o.starts_with("https://127.0.0.1")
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
    tokio::spawn(forward_agent_events(
        state.daemon.session_manager.subscribe_all_events(),
        sink.clone(),
        closed.clone(),
    ));
    tokio::spawn(forward_roster_changes(
        state.daemon.session_manager.subscribe_roster_changes(),
        state.daemon.session_manager.clone(),
        sink.clone(),
        closed.clone(),
    ));

    while let Some(msg) = stream.next().await {
        match msg {
            Ok(Message::Text(t)) => handle_text(&t, &state, &sink).await,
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
    closed: CancellationToken,
) {
    loop {
        tokio::select! {
            received = events.recv() => match received {
                Ok((session_id, agent_id, event)) => {
                    let n = AgentEventNotification { session_id, agent_id, event };
                    if notify(&sink, "agent.event", &n).await.is_err() {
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

/// roster 变化转发任务：名册变更广播 → 重算该会话 roster → 本连接的
/// session.roster notification。执行单元条的数据源——集合一变客户端即更新，
/// 不用轮询。变化密集时按到达顺序逐条推（客户端替换式消费，重复无害）
async fn forward_roster_changes(
    mut changes: broadcast::Receiver<String>,
    sessions: Arc<SessionManager>,
    sink: WsSink,
    closed: CancellationToken,
) {
    loop {
        tokio::select! {
            received = changes.recv() => match received {
                Ok(session_id) => {
                    let Some(roster) = sessions.session_roster(&session_id).await else { continue };
                    let n = SessionRosterNotification { session_id, roster };
                    if notify(&sink, "session.roster", &n).await.is_err() {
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

async fn handle_text(text: &str, state: &WsState, sink: &WsSink) {
    let req: Request = match serde_json::from_str(text) {
        Ok(r) => r,
        Err(e) => {
            reply(
                sink,
                Response::error(Id::Num(0), wem_protocol::jsonrpc::PARSE_ERROR, format!("JSON 解析失败: {e}")),
            )
            .await;
            return;
        }
    };
    let resp = dispatch(&req, state, sink).await;
    reply(sink, resp).await;
}

/// method 总路由：会话命名空间（agent_rpc 内部再分 sessions/session/agent）
/// 与 knowledge 命名空间。
async fn dispatch(req: &Request, state: &WsState, sink: &WsSink) -> Response {
    let id = req.id.clone();
    let result = if let Some(method) = req.method.strip_prefix("settings.") {
        crate::settings::handle(method, &req.params, &state.settings)
    } else if let Some(method) = req.method.strip_prefix("audio.") {
        audio_rpc::handle(method, &req.params, &state.daemon).await
    } else if req.method.starts_with("session")
        || req.method.starts_with("agent.")
        || req.method.starts_with("projects.")
    {
        agent_rpc::handle(&req.method, &req.params, state, sink).await
    } else if let Some(method) = req.method.strip_prefix("documents.") {
        knowledge_rpc::handle_document(method, &req.params, state).await
    } else if let Some(method) = req.method.strip_prefix("blocks.") {
        knowledge_rpc::handle_block(method, &req.params, state).await
    } else {
        Err(AppError::BadRequest(format!("未知 method: {}（METHOD_NOT_FOUND）", req.method)))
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
        && !k.is_empty() {
            let tail: String = k.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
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
                        arr.iter().find(|op| op.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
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
        AppError::VersionConflict(m) => (wem_protocol::jsonrpc::VERSION_CONFLICT, format!("版本冲突: {m}")),
        AppError::CycleReference => (wem_protocol::jsonrpc::CYCLE_REFERENCE, "循环引用".to_string()),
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
    let n = Notification::new(method, serde_json::to_value(params).unwrap_or_default());
    let text = serde_json::to_string(&n).unwrap_or_default();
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
        };
        let _ = notify(
            &sink,
            "agent.error",
            &json!({ "session_id": session_id, "error": msg }),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::origin_allowed;

    /// Origin 三形态：本机来源放行（dev localhost / loadFile file:// /
    /// webview 前缀），外部网页拒绝
    #[test]
    fn origin_gate() {
        assert!(origin_allowed("http://localhost:5173"));
        assert!(origin_allowed("http://127.0.0.1:8080"));
        assert!(origin_allowed("file://"));
        assert!(origin_allowed("vscode-webview://abc"));
        assert!(!origin_allowed("https://evil.com"));
        assert!(!origin_allowed("http://192.168.1.10:6809"));
    }
}
