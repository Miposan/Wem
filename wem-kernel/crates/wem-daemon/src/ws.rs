//! WebSocket + JSON-RPC 端点（`/ws`）
//!
//! 客户端连上后发 JSON-RPC 2.0 请求，server 返回响应；`agent.chat` 走流式
//! （server→client notification 推送 AgentEvent）。method 是 HTTP handler 的
//! 「协议无关」包装，block/document 操作基于 DocumentService/BlockService。
//!
//! 并发收发：axum 0.8 的 WebSocket 是 `Stream + Sink`，用 `futures::StreamExt::split`
//! 拆成 sink（推送）+ stream（收请求），sink 用 `Arc<Mutex>` 共享给 agent.chat 推送 task。

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::IntoResponse;
use futures::sink::SinkExt;
use futures::stream::{SplitSink, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use wem_core::agent::permission::ApprovalDecision;
use wem_core::agent::runtime::AgentRuntime;
use wem_core::agent::session::{AgentEvent, SessionConfig};
use wem_core::knowledge::service::{BlockService, DocumentService};
use wem_core::knowledge::storage::LoroBackend;
use wem_core::dto::request;
use wem_core::dto::response::{BreadcrumbResult, DocumentContentResult};
use wem_core::error::AppError;
use wem_core::repo::Db;

use crate::agent_handler::{AgentState, CreateSessionReq};
use crate::jsonrpc::{self, Id, Notification, Request, Response};

/// 推送端类型（split 出来的 sink 半边，Arc<Mutex> 共享给推送 task）。
type WsSink = Arc<Mutex<SplitSink<WebSocket, Message>>>;

/// `/ws` 共享状态：block 后端 + db（派生索引 / session）+ agent runtime。
#[derive(Clone)]
pub struct WsState {
    pub db: Db,
    pub backend: Arc<LoroBackend>,
    pub agent: Arc<AgentState>,
}

/// `/ws` 入口。
pub async fn ws_handler(ws: WebSocketUpgrade, State(state): State<WsState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

/// 消息循环：split 出 sink 和 stream，sink 共享给推送 task。
async fn handle_socket(socket: WebSocket, state: WsState) {
    let (sink, mut stream) = socket.split();
    let sink: WsSink = Arc::new(Mutex::new(sink));
    while let Some(msg) = stream.next().await {
        match msg {
            Ok(Message::Text(t)) => handle_text(&t, &state, &sink).await,
            Ok(Message::Close(_)) | Err(_) => break,
            _ => continue,
        }
    }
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

/// method 分发（async block 内用 `?`，外层 match 转 Response）。
///
/// block/document 操作每次构造薄包装的 DocumentService/BlockService（Arc clone，
/// 开销极小）；agent 操作走 runtime。
async fn dispatch(req: &Request, state: &WsState, sink: &WsSink) -> Response {
    let id = req.id.clone();
    let doc = DocumentService::new(state.backend.clone());
    let block = BlockService::new(state.backend.clone());
    let runtime = state.agent.runtime.clone();
    let method_not_found =
        |m: &str| AppError::BadRequest(format!("未知 method: {m}（METHOD_NOT_FOUND）"));

    let result: Result<Value, AppError> = async {
        match req.method.as_str() {
            // ── documents ──
            "documents.list" => {
                let r: request::ListChildrenReq = decode(&req.params)?;
                to_value(doc.list_children(r.parent_id.as_deref())?)
            }
            "documents.get" => {
                let r: request::GetDocumentReq = decode(&req.params)?;
                let document = doc
                    .get(&r.id)?
                    .ok_or_else(|| AppError::NotFound(r.id.clone()))?;
                let blocks = block.list(&r.id)?;
                to_value(DocumentContentResult { document, blocks })
            }
            "documents.create" => {
                let r: request::CreateDocumentReq = decode(&req.params)?;
                to_value(doc.create(
                    &r.title,
                    r.parent_id.as_deref(),
                    r.icon.as_deref(),
                    "system",
                )?)
            }
            "documents.rename" => {
                let r: request::RenameDocumentReq = decode(&req.params)?;
                doc.rename(&r.id, &r.title)?;
                to_value(json!({ "ok": true }))
            }
            "documents.move" => {
                let r: request::MoveDocumentReq = decode(&req.params)?;
                doc.move_to(&r.id, r.target_parent_id.as_deref())?;
                to_value(json!({ "ok": true }))
            }
            "documents.delete" => {
                let r: request::DeleteDocumentReq = decode(&req.params)?;
                doc.delete(&r.id)?;
                to_value(json!({ "ok": true }))
            }
            "documents.breadcrumb" => {
                let r: request::GetDocumentReq = decode(&req.params)?;
                to_value(BreadcrumbResult {
                    items: doc.breadcrumb(&r.id)?,
                })
            }

            // ── blocks ──
            "blocks.create" => {
                let r: request::CreateBlockReq = decode(&req.params)?;
                let b = block.create(&r.doc_id, r.block_type, r.parent_id.as_deref(), "system")?;
                if let Some(c) = &r.content {
                    if !c.is_empty() {
                        block.update_content(&r.doc_id, &b.block_id, c)?;
                    }
                }
                to_value(block.get(&r.doc_id, &b.block_id)?.unwrap_or(b))
            }
            "blocks.get" => {
                let r: request::GetBlockReq = decode(&req.params)?;
                to_value(block.get(&r.doc_id, &r.id)?.ok_or_else(|| AppError::NotFound(r.id))?)
            }
            "blocks.update" => {
                let r: request::UpdateBlockReq = decode(&req.params)?;
                if let Some(c) = r.content {
                    block.update_content(&r.doc_id, &r.id, &c)?;
                }
                if let Some(p) = r.properties {
                    block.update_properties(&r.doc_id, &r.id, &p)?;
                }
                to_value(json!({ "ok": true }))
            }
            "blocks.move" => {
                let r: request::MoveBlockReq = decode(&req.params)?;
                block.move_block(&r.doc_id, &r.id, r.target_parent_id.as_deref())?;
                to_value(json!({ "ok": true }))
            }
            "blocks.delete" => {
                let r: request::DeleteBlockReq = decode(&req.params)?;
                block.delete(&r.doc_id, &r.id)?;
                to_value(json!({ "ok": true }))
            }
            "blocks.list" => {
                let r: request::ListBlocksReq = decode(&req.params)?;
                to_value(block.list(&r.doc_id)?)
            }

            // ── agent ──
            "agent.sessions.create" => {
                let r: CreateSessionReq = decode(&req.params)?;
                let sid = runtime.create_session(build_config(r));
                to_value(json!({ "session_id": sid }))
            }
            "agent.sessions.list" => {
                to_value(json!({ "sessions": runtime.list_session_summaries() }))
            }
            "agent.chat" => {
                let p: ChatParams = decode(&req.params)?;
                let runtime = runtime.clone();
                let sink = sink.clone();
                tokio::spawn(async move {
                    push_chat(runtime, &p.session_id, p.message, p.request_id, sink).await;
                });
                to_value(json!({ "ok": true }))
            }
            "agent.resolvePermission" => {
                let p: ResolvePermissionParams = decode(&req.params)?;
                runtime
                    .resolve_permission(&p.session_id, p.decision)
                    .await
                    .map_err(|e| AppError::Internal(format!("{e:?}")))?;
                to_value(json!({ "ok": true }))
            }
            "agent.abort" => {
                let p: SessionIdParams = decode(&req.params)?;
                runtime.abort_session(&p.session_id);
                to_value(json!({ "ok": true }))
            }

            _ => return Err(method_not_found(&req.method)),
        }
    }
    .await;

    match result {
        Ok(v) => Response::success(id, v),
        Err(e) => app_error_to_response(id, e),
    }
}

/// `agent.chat` 流式推送：runtime 事件 → `agent.event` notification。
async fn push_chat(
    runtime: Arc<AgentRuntime>,
    session_id: &str,
    message: String,
    request_id: Option<String>,
    sink: WsSink,
) {
    match runtime.start_chat_stream(session_id, message, request_id).await {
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

// ─── 参数类型 ──────────────────────────────────────────────────

#[derive(Deserialize)]
struct ChatParams {
    session_id: String,
    message: String,
    request_id: Option<String>,
}

#[derive(Deserialize)]
struct ResolvePermissionParams {
    session_id: String,
    decision: ApprovalDecision,
}

#[derive(Deserialize)]
struct SessionIdParams {
    session_id: String,
}

// ─── 辅助 ──────────────────────────────────────────────────────

fn build_config(r: CreateSessionReq) -> SessionConfig {
    let mut c = SessionConfig::default();
    if let Some(m) = r.model {
        c.model = m;
    }
    if let Some(t) = r.temperature {
        c.temperature = t;
    }
    if let Some(s) = r.max_steps {
        c.max_steps = s;
    }
    if let Some(ctx) = r.max_context_tokens {
        c.max_context_tokens = Some(ctx);
    }
    if let Some(p) = r.system_prompt {
        c.system_prompt_override = if p.is_empty() { None } else { Some(p) };
    }
    if let Some(d) = r.working_dir {
        c.working_dir = PathBuf::from(d);
    }
    if let Some(t) = r.allowed_tools {
        c.allowed_tools = t;
    }
    c
}

fn decode<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, AppError> {
    serde_json::from_value(params.clone())
        .map_err(|e| AppError::BadRequest(format!("参数错误: {e}")))
}

fn to_value<T: serde::Serialize>(v: T) -> Result<Value, AppError> {
    serde_json::to_value(v).map_err(|e| AppError::Internal(format!("序列化失败: {e}")))
}

fn app_error_to_response(id: Id, e: AppError) -> Response {
    let (code, msg) = match &e {
        AppError::BadRequest(m) => (jsonrpc::INVALID_PARAMS, m.clone()),
        AppError::NotFound(m) => (-32001, format!("未找到: {m}")),
        AppError::VersionConflict(m) => (-32002, format!("版本冲突: {m}")),
        AppError::CycleReference => (-32003, "循环引用".to_string()),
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
