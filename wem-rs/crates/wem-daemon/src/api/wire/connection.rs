//! 一条 WS 连接的接收半边：握手闸门、Origin 校验、读写循环。
//!
//! 写半边在 stream（有界队列 + 独占 socket 的 writer 任务）：每条连接只有一个
//! writer 握着真实 socket，别的任务只往队列里投递。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use dashmap::DashMap;
use futures::stream::StreamExt;
use tokio_util::sync::CancellationToken;

use wem_protocol::wire::jsonrpc::{Id, Request, Response};

use super::reply;
use super::stream::{self, ConnectionSubscriptions, WsSink};
use crate::DaemonState;
use crate::api::dispatch;
use crate::knowledge::Knowledge;

/// /ws 共享状态：内核 + 知识库 + 活跃连接注册表（每连接一个发送端）
#[derive(Clone)]
pub(crate) struct WsState {
    pub daemon: Arc<DaemonState>,
    /// 知识库：一个工作空间和盯着它的监听，文档从这里读写
    pub knowledge: Arc<Knowledge>,
    pub connections: Arc<DashMap<usize, WsSink>>,
    pub next_conn_id: Arc<AtomicUsize>,
    /// 用户设置持久化（settings.get/set RPC；settings.json 在数据目录）
    pub settings: crate::config::settings::SettingsState,
}

/// 一条连接的私有部分：往哪写、握着哪些订阅、什么时候停。
/// 路由表把它交给需要它的处理函数（订阅要加转发任务，session.send 要回发起方）。
pub(crate) struct Connection {
    pub(crate) sink: WsSink,
    pub(crate) subscriptions: ConnectionSubscriptions,
    pub(crate) closed: CancellationToken,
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

/// 连接的生命周期：开出发送队列、进注册表、按条读、断开后收拾。
/// 每个 Session/Agent 只有在客户端显式订阅后才建立转发任务。
async fn handle_socket(socket: WebSocket, state: WsState) {
    let (socket_writer, mut incoming) = socket.split();
    let closed = CancellationToken::new();
    let sink = stream::start_writer(socket_writer, closed.clone());
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    state.connections.insert(conn_id, sink.clone());
    let conn = Connection {
        sink,
        subscriptions: ConnectionSubscriptions::new(),
        closed: closed.clone(),
    };

    while let Some(msg) = incoming.next().await {
        match msg {
            Ok(Message::Text(t)) => handle_text(&t, &state, &conn).await,
            Ok(Message::Close(_)) | Err(_) => break,
            _ => continue,
        }
    }
    closed.cancel();
    state.connections.remove(&conn_id);
}

/// 一条文本消息：解析成 JSON-RPC 请求，按方法名进路由表，应答投回发送队列。
async fn handle_text(text: &str, state: &WsState, conn: &Connection) {
    let request: Request = match serde_json::from_str(text) {
        Ok(request) => request,
        Err(error) => {
            reply::send(
                &conn.sink,
                Response::error(
                    Id::Num(0),
                    wem_protocol::wire::jsonrpc::PARSE_ERROR,
                    format!("JSON 解析失败: {error}"),
                ),
            )
            .await;
            return;
        }
    };
    let response = dispatch(request, state, conn).await;
    reply::send(&conn.sink, response).await;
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
