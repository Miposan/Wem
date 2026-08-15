//! WebSocket + JSON-RPC 端点（`/ws`）
//!
//! 客户端连上后发 JSON-RPC 2.0 请求，server 返回响应；`agent.chat` 走流式
//! （server→client notification 推送 AgentEvent）。
//!
//! 模块组织：
//! - [`jsonrpc`] — JSON-RPC 2.0 协议类型（请求/响应/通知 + 错误码）
//! - [`agent_rpc`] — `agent.*` 命名空间的 handler（会话/聊天/权限/模型/统计）
//! - [`knowledge_rpc`] — `documents.*` / `blocks.*` 命名空间的 handler（知识库 CRUD）
//!
//! 并发收发：axum 0.8 的 WebSocket 是 `Stream + Sink`，用 `futures::StreamExt::split`
//! 拆成 sink（推送）+ stream（收请求），sink 用 `Arc<Mutex>` 共享给 agent.chat 推送 task。

mod agent_rpc;
mod jsonrpc;
mod knowledge_rpc;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::IntoResponse;
use dashmap::DashMap;
use futures::sink::SinkExt;
use futures::stream::{SplitSink, StreamExt};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use wem_core::agent::hub::AgentHub;
use wem_core::error::AppError;
use wem_core::knowledge::storage::{SqliteStore, StoreEvent};
use wem_protocol::event::AgentEvent;

use crate::agent_handler::AgentState;
use jsonrpc::{Id, Notification, Request, Response};

// ─── 共享状态 ────────────────────────────────────────────────────

/// 推送端类型（split 出来的 sink 半边，Arc<Mutex> 共享给推送 task）。
/// pub：server.rs 需要创建 `Arc<DashMap<usize, WsSink>>` 传给 store 广播器。
pub type WsSink = Arc<Mutex<SplitSink<WebSocket, Message>>>;

/// `/ws` 共享状态：agent runtime + knowledge 主存储（SQLite）+ 活跃连接注册表
#[derive(Clone)]
pub struct WsState {
    pub agent: Arc<AgentState>,
    /// 知识库主存储（SQLite，权威数据源）
    pub store: Arc<SqliteStore>,
    pub connections: Arc<DashMap<usize, WsSink>>,
    pub next_conn_id: Arc<AtomicUsize>,
}

// ─── socket 生命周期 ─────────────────────────────────────────────

/// `/ws` 入口。
pub async fn ws_handler(ws: WebSocketUpgrade, State(state): State<WsState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

/// 消息循环：split 出 sink 和 stream，sink 共享给推送 task。
async fn handle_socket(socket: WebSocket, state: WsState) {
    let (sink, mut stream) = socket.split();
    let sink: WsSink = Arc::new(Mutex::new(sink));
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    state.connections.insert(conn_id, sink.clone());
    while let Some(msg) = stream.next().await {
        match msg {
            Ok(Message::Text(t)) => handle_text(&t, &state, &sink).await,
            Ok(Message::Close(_)) | Err(_) => break,
            _ => continue,
        }
    }
    state.connections.remove(&conn_id);
}

async fn handle_text(text: &str, state: &WsState, sink: &WsSink) {
    let req: Request = match serde_json::from_str(text) {
        Ok(r) => r,
        Err(e) => {
            reply(
                sink,
                Response::error(Id::Num(0), jsonrpc::PARSE_ERROR, format!("JSON 解析失败: {e}")),
            )
            .await;
            return;
        }
    };
    let resp = dispatch(&req, state, sink).await;
    reply(sink, resp).await;
}

/// method 总路由：聊天室命名空间（agent_rpc 内部再分 chat_rooms/chat_room/agent）
/// 与 knowledge 命名空间。
async fn dispatch(req: &Request, state: &WsState, sink: &WsSink) -> Response {
    let id = req.id.clone();
    let result = if req.method.starts_with("chat_room")
        || req.method.starts_with("agent.")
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

// ─── 序列化 / 应答辅助 ──────────────────────────────────────────

pub(super) fn decode<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, AppError> {
    serde_json::from_value(params.clone())
        .map_err(|e| AppError::BadRequest(format!("参数错误: {e}")))
}

pub(super) fn to_value<T: serde::Serialize>(v: T) -> Result<Value, AppError> {
    serde_json::to_value(v).map_err(|e| AppError::Internal(format!("序列化失败: {e}")))
}

fn app_error_to_response(id: Id, e: AppError) -> Response {
    let (code, msg) = match &e {
        AppError::BadRequest(m) => (jsonrpc::INVALID_PARAMS, m.clone()),
        AppError::NotFound(m) => (jsonrpc::NOT_FOUND, format!("未找到: {m}")),
        AppError::VersionConflict(m) => (jsonrpc::VERSION_CONFLICT, format!("版本冲突: {m}")),
        AppError::CycleReference => (jsonrpc::CYCLE_REFERENCE, "循环引用".to_string()),
        AppError::Internal(m) => (jsonrpc::INTERNAL_ERROR, m.clone()),
    };
    Response::error(id, code, msg)
}

async fn reply(sink: &WsSink, resp: Response) {
    let text = serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"响应序列化失败"}}"#.to_string()
    });
    let _ = sink.lock().await.send(Message::Text(text.into())).await;
}

async fn notify<T: serde::Serialize>(
    sink: &WsSink,
    method: &str,
    params: &T,
) -> Result<(), axum::Error> {
    let n = Notification::new(method, serde_json::to_value(params).unwrap_or_default());
    let text = serde_json::to_string(&n).unwrap_or_default();
    sink.lock().await.send(Message::Text(text.into())).await
}

// ─── 流式推送 ────────────────────────────────────────────────────

/// `chat_room.send` 流式推送：runtime 事件 → `agent.event` notification。
pub(super) async fn push_chat(
    runtime: Arc<AgentHub>,
    chat_room_id: &str,
    message: String,
    request_id: Option<String>,
    sink: WsSink,
) {
    match runtime.start_chat_stream(chat_room_id, message, request_id).await {
        Ok(mut rx) => {
            while let Ok(ev) = rx.recv().await {
                let _ = notify(&sink, "agent.event", &ev).await;
                if matches!(ev, AgentEvent::Done | AgentEvent::Error { .. }) {
                    break;
                }
            }
        }
        Err(e) => {
            let _ = notify(&sink, "agent.error", &json!({ "error": format!("{e:?}") })).await;
        }
    }
}

// ─── store 变更广播 ──────────────────────────────────────────────

/// 订阅 store 变更并广播给所有活跃 WS 连接（daemon 启动时 spawn 一次）。
///
/// store 是知识库单一真相来源：人经 RPC、agent 经 doc_* 工具、未来 Loro 远端
/// update 都会写入 store 并发出 [`StoreEvent`]。这里统一转发给前端，取代 RPC
/// handler 里零散的显式广播（单一广播来源，避免重复/遗漏）。
pub fn spawn_store_broadcaster(
    store: Arc<SqliteStore>,
    connections: Arc<DashMap<usize, WsSink>>,
) {
    tokio::spawn(async move {
        let mut rx = store.subscribe();
        while let Ok(ev) = rx.recv().await {
            let (method, params) = store_event_to_notification(&ev);
            broadcast(&connections, method, params).await;
        }
    });
}

/// [`StoreEvent`] → (notification method, params)。前端订阅这些 method（见 WemEditor / Sidebar）。
fn store_event_to_notification(ev: &StoreEvent) -> (&'static str, serde_json::Value) {
    match ev {
        StoreEvent::DocumentCreated { document } => {
            ("document.created", json!({ "document": document }))
        }
        StoreEvent::DocumentUpdated { doc_id } => {
            ("document.updated", json!({ "doc_id": doc_id }))
        }
        StoreEvent::DocumentDeleted { doc_id } => {
            ("document.deleted", json!({ "doc_id": doc_id }))
        }
        StoreEvent::BlockCreated { block } => ("block.created", json!({ "block": block })),
        StoreEvent::BlockUpdated { doc_id, block_id } => {
            ("block.updated", json!({ "doc_id": doc_id, "block_id": block_id }))
        }
        StoreEvent::BlockDeleted { doc_id, block_id } => {
            ("block.deleted", json!({ "doc_id": doc_id, "block_id": block_id }))
        }
    }
}

/// 广播 notification 给所有连接（先 collect sinks clone 释放读锁，再逐个 notify）。
async fn broadcast(connections: &DashMap<usize, WsSink>, method: &str, params: serde_json::Value) {
    let sinks: Vec<WsSink> = connections.iter().map(|e| e.value().clone()).collect();
    for sink in &sinks {
        let _ = notify(sink, method, &params).await;
    }
}
