//! 连接的生命周期：/ws 入口、Origin 闸门、每条连接的消息循环。
//!
//! 每条连接只有一个 writer 任务持有真实 socket，其他任务只向有界队列投递；
//! 读到的每条文本按 JSON-RPC 解析后交给 dispatch 或订阅处理。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use dashmap::DashMap;
use futures::sink::SinkExt;
use futures::stream::StreamExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use wem_protocol::jsonrpc::{Id, Request, Response};
use wem_protocol::rpc::methods as m;

use super::dispatch::dispatch;
use super::respond::reply;
use super::subscribe::{
    ConnectionSubscriptions, agent_subscribe, agent_unsubscribe, session_subscribe,
    session_unsubscribe,
};

use crate::DaemonState;
use crate::knowledge::Knowledge;

/// 每条连接只有一个 writer 持有真实 socket；其他任务只向这个有界队列投递。
pub(crate) type WsSink = mpsc::Sender<Message>;

const CONNECTION_OUTBOX: usize = 256;

/// /ws 共享状态：agent runtime + 知识库 + 活跃连接注册表
#[derive(Clone)]
pub(crate) struct WsState {
    pub daemon: Arc<DaemonState>,
    /// 知识库：一个工作空间和盯着它的监听，文档从这里读写
    pub knowledge: Arc<Knowledge>,
    pub connections: Arc<DashMap<usize, WsSink>>,
    pub next_conn_id: Arc<AtomicUsize>,
    /// 用户设置持久化（settings.get/set RPC；settings.json 在数据目录）
    pub settings: crate::settings::SettingsState,
}

/// /ws 入口。daemon 只监听 127.0.0.1——回环绑定是访问边界；另校验 Origin：
/// 浏览器发出的握手带自己的 Origin，页面脚本不能把它改成任意值，只允许本机来源；
/// 无 Origin 的 TUI / VSCode 扩展宿主等本机 Node 客户端放行。Electron 生产页
/// 由主进程把固定 /ws 的握手规范化成回环 HTTP 后再交给这里校验。
/// 挡的是「本机恶意网页连回环端口借 agent 执行命令」——WebSocket 不受同源限制
pub(crate) async fn ws_handler(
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

/// 消息循环：每个 Session/Agent 只有在客户端显式订阅后才建立转发任务。
async fn handle_socket(socket: WebSocket, state: WsState) {
    let (mut socket_sink, mut stream) = socket.split();
    let (sink, mut outbox) = mpsc::channel(CONNECTION_OUTBOX);
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    state.connections.insert(conn_id, sink.clone());

    let closed = CancellationToken::new();
    let subscriptions = ConnectionSubscriptions::new();
    let writer_closed = closed.clone();
    tokio::spawn(async move {
        while let Some(message) = outbox.recv().await {
            if socket_sink.send(message).await.is_err() {
                break;
            }
        }
        writer_closed.cancel();
    });

    while let Some(msg) = stream.next().await {
        match msg {
            Ok(Message::Text(t)) => handle_text(&t, &state, &sink, &subscriptions, &closed).await,
            Ok(Message::Close(_)) | Err(_) => break,
            _ => continue,
        }
    }
    closed.cancel();
    state.connections.remove(&conn_id);
}

/// 一条文本消息：解析成 JSON-RPC 请求，按方法分发，应答。
/// 四个订阅方法管理这条连接的转发任务，走 subscribe；其余走总路由。
async fn handle_text(
    text: &str,
    state: &WsState,
    sink: &WsSink,
    subscriptions: &ConnectionSubscriptions,
    closed: &CancellationToken,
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
    let resp = match req.method.as_str() {
        m::SESSION_SUBSCRIBE => session_subscribe(req, state, sink, subscriptions, closed).await,
        m::SESSION_UNSUBSCRIBE => session_unsubscribe(req, subscriptions).await,
        m::AGENT_SUBSCRIBE => agent_subscribe(req, state, sink, subscriptions, closed).await,
        m::AGENT_UNSUBSCRIBE => agent_unsubscribe(req, subscriptions).await,
        _ => dispatch(&req, state, sink).await,
    };
    reply(sink, resp).await;
}

#[cfg(test)]
mod tests {
    use super::origin_allowed;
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
