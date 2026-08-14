//! WebSocket + JSON-RPC 端点（`/ws`）
//!
//! 客户端连上后发 JSON-RPC 2.0 请求，server 返回响应；`agent.chat` 走流式
//! （server→client notification 推送 AgentEvent）。
//!
//! knowledge 的文档/块操作**不再在此暴露**（老 REST/JSON-RPC CRUD 已删）；
//! 新架构走 Loro 同步网关（前端持 LoroDoc 副本，WS 收发 update），待重新设计。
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
use wem_core::agent::runtime::AgentRuntimeHub;
use wem_core::agent::session::{AgentEvent, AgentConfig, UserContext};
use wem_core::error::AppError;

use std::sync::atomic::{AtomicUsize, Ordering};

use dashmap::DashMap;

use crate::agent_handler::{AgentState, CreateSessionReq};
use crate::jsonrpc::{self, Id, Notification, Request, Response};
use wem_core::knowledge::model::{Block, BlockProperties, BlockType, Document, MoveTarget};
use wem_core::knowledge::storage::{BlockStore, DocumentStore, SqliteStore, StoreEvent};

/// 推送端类型（split 出来的 sink 半边，Arc<Mutex> 共享给推送 task）。
/// pub：server.rs 需要创建 `Arc<DashMap<usize, WsSink>>` 传给 store 广播器。
pub type WsSink = Arc<Mutex<SplitSink<WebSocket, Message>>>;

/// `/ws` 共享状态：agent runtime + knowledge 主存储（SQLite）+ 可选 Loro 同步 + 连接
#[derive(Clone)]
pub struct WsState {
    pub agent: Arc<AgentState>,
    /// 知识库主存储（SQLite，权威数据源）
    pub store: Arc<SqliteStore>,
    pub connections: Arc<DashMap<usize, WsSink>>,
    pub next_conn_id: Arc<AtomicUsize>,
}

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

/// method 分发（async block 内用 `?`，外层 match 转 Response）。
async fn dispatch(req: &Request, state: &WsState, sink: &WsSink) -> Response {
    let id = req.id.clone();
    let runtime = state.agent.runtime.clone();
    let method_not_found =
        |m: &str| AppError::BadRequest(format!("未知 method: {m}（METHOD_NOT_FOUND）"));

    let result: Result<Value, AppError> = async {
        match req.method.as_str() {
            "agent.sessions.create" => {
                let r: CreateSessionReq = decode(&req.params)?;
                let sid = runtime.create_session(build_config(r));
                to_value(json!({ "session_id": sid }))
            }
            "agent.sessions.list" => {
                to_value(json!({ "sessions": runtime.list_session_summaries(None) }))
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
            "agent.resolve_permission" => {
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
            "agent.config.get" => {
                to_value(&state.agent.config_info)
            }
            "agent.sessions.destroy" => {
                let p: SessionIdParams = decode(&req.params)?;
                let ok = runtime.destroy_session(&p.session_id);
                to_value(json!({ "ok": ok }))
            }
            "agent.update_context" => {
                let p: UpdateContextParams = decode(&req.params)?;
                runtime
                    .update_user_context(&p.session_id, p.context)
                    .await
                    .map_err(|e| AppError::Internal(format!("{e:?}")))?;
                to_value(json!({ "ok": true }))
            }
            "agent.model.list" => {
                to_value(json!({ "models": runtime.list_models() }))
            }
            "agent.stats" => {
                to_value(&runtime.stats())
            }
            "agent.sessions.get" => {
                let p: SessionIdParams = decode(&req.params)?;
                let session = runtime
                    .get_session(&p.session_id)
                    .ok_or_else(|| AppError::NotFound(format!("session {}", p.session_id)))?;
                let rt = runtime
                    .get_runtime(&p.session_id)
                    .ok_or_else(|| AppError::NotFound(format!("runtime {}", p.session_id)))?;
                let s = session.lock().await;
                let messages = s.messages.clone();
                let mode = rt.lock().await.permission.lock().await.mode();
                to_value(json!({ "messages": messages, "mode": mode }))
            }
            "agent.sessions.set_model" => {
                let p: SetModelParams = decode(&req.params)?;
                runtime
                    .set_session_model(&p.session_id, p.model)
                    .await
                    .map_err(|e| AppError::BadRequest(e))?;
                to_value(json!({ "ok": true }))
            }

            // ─── knowledge documents（CRUD + 变更广播）──────────────────
            "documents.list" => {
                let docs = state.store.list_all_documents()?;
                to_value(json!({ "documents": docs }))
            }
            "documents.create" => {
                let p: CreateDocumentParams = decode(&req.params)?;
                let doc = build_document(p);
                state.store.create_document(&doc)?;
                to_value(doc)
            }
            "documents.get" => {
                let p: IdParams = decode(&req.params)?;
                let doc = state.store.get_document(&p.id)?;
                to_value(json!({ "document": doc }))
            }
            "documents.rename" => {
                let p: RenameDocumentParams = decode(&req.params)?;
                state.store.rename_document(&p.id, &p.title)?;
                to_value(json!({ "ok": true }))
            }
            "documents.move" => {
                let p: MoveDocumentParams = decode(&req.params)?;
                state.store.move_document(&p.id, p.parent.as_deref())?;
                to_value(json!({ "ok": true }))
            }
            "documents.delete" => {
                let p: IdParams = decode(&req.params)?;
                state.store.delete_document(&p.id)?;
                to_value(json!({ "ok": true }))
            }

            // ─── knowledge blocks（CRUD + 变更广播）───────────────────
            "blocks.list" => {
                let p: DocIdParams = decode(&req.params)?;
                let blocks = state.store.list_blocks(&p.doc_id)?;
                to_value(json!({ "blocks": blocks }))
            }
            "blocks.search" => {
                // 全文搜索：query + 可选 doc_id + 可选 limit
                let p: SearchParams = decode(&req.params)?;
                let blocks = state.store.search_blocks(&p.query, p.doc_id.as_deref(), p.limit.unwrap_or(50))?;
                to_value(json!({ "blocks": blocks }))
            }
            "blocks.get" => {
                let p: BlockIdParams = decode(&req.params)?;
                let block = state.store.get_block(&p.doc_id, &p.block_id)?;
                to_value(json!({ "block": block }))
            }
            "blocks.create" => {
                let p: CreateBlockParams = decode(&req.params)?;
                let after = p.after.clone();
                let before = p.before.clone();
                // 先校验定位目标存在：避免先落库再 move 失败（残留块 + 无广播 + UI 与存储不一致）
                if let Some(sib) = after.as_deref().or(before.as_deref()) {
                    if state.store.get_block(&p.doc_id, sib)?.is_none() {
                        return Err(AppError::BadRequest(format!("定位目标块不存在: {sib}")));
                    }
                }
                let mut block = build_block(p)?;
                state.store.create_block(&block)?;
                // 定位（平铺语义：默认 append 到文档末尾；after/before 重排线性位置）
                if after.is_some() || before.is_some() {
                    if let Some(sibling) = after {
                        state
                            .store
                            .move_block(&block.doc_id, &block.block_id, MoveTarget::After(sibling))?;
                    } else if let Some(sibling) = before {
                        state
                            .store
                            .move_block(&block.doc_id, &block.block_id, MoveTarget::Before(sibling))?;
                    }
                    // 重读获取 move 后的真实 sort（前端按 sort 渲染顺序）
                    if let Some(updated) = state.store.get_block(&block.doc_id, &block.block_id)? {
                        block = updated;
                    }
                }
                to_value(block)
            }
            "blocks.update_content" => {
                let p: UpdateBlockContentParams = decode(&req.params)?;
                state.store.update_block_content(&p.doc_id, &p.block_id, &p.content)?;
                to_value(json!({ "ok": true }))
            }
            "blocks.update" => {
                let p: UpdateBlockParams = decode(&req.params)?;
                let block_type: Option<BlockType> = match &p.block_type {
                    Some(bt) => {
                        let parsed = serde_json::from_str::<BlockType>(&format!("\"{bt}\""))
                            .map_err(|e| AppError::BadRequest(format!("未知 block_type {bt}: {e}")))?;
                        Some(parsed)
                    }
                    None => None,
                };
                // 一次 commit（原子更新：type/content/properties 同时落盘）
                state.store.update_block(
                    &p.doc_id,
                    &p.block_id,
                    block_type,
                    p.content.as_deref(),
                    p.properties.as_ref(),
                )?;
                to_value(json!({ "ok": true }))
            }
            "blocks.move" => {
                let p: MoveBlockParams = decode(&req.params)?;
                // 平铺语义：只重排线性位置（after/before），列表嵌套由 indent 表达
                let target = match (p.after.as_deref(), p.before.as_deref()) {
                    (Some(after), _) => MoveTarget::After(after.to_string()),
                    (_, Some(before)) => MoveTarget::Before(before.to_string()),
                    _ => return Err(AppError::BadRequest("blocks.move 需要 after 或 before".into())),
                };
                state.store.move_block(&p.doc_id, &p.block_id, target)?;
                // indent 更新（可选，单独调 update 会重建派生索引）
                if let Some(indent) = p.indent {
                    // 更新 indent：读块 → 改 → 写回 properties 路径不合适，直接 SQL 更新 + 重建索引
                    state.store.set_block_indent(&p.doc_id, &p.block_id, indent)?;
                }
                to_value(json!({ "ok": true }))
            }
            "blocks.delete" => {
                let p: BlockIdParams = decode(&req.params)?;
                state.store.delete_block(&p.doc_id, &p.block_id)?;
                to_value(json!({ "ok": true }))
            }
            "blocks.replace_all" => {
                let p: ReplaceBlocksParams = decode(&req.params)?;
                state.store.replace_doc_blocks(&p.doc_id, &p.blocks)?;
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
    runtime: Arc<AgentRuntimeHub>,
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

#[derive(Deserialize)]
struct UpdateContextParams {
    session_id: String,
    context: UserContext,
}

#[derive(Deserialize)]
struct SetModelParams {
    session_id: String,
    model: String,
}

#[derive(Deserialize)]
struct ReplaceBlocksParams {
    doc_id: String,
    blocks: Vec<Block>,
}

// ─── knowledge 参数类型 ────────────────────────────────────────

#[derive(Deserialize)]
struct CreateDocumentParams {
    /// 前端生成的稳定 ID（uuid）；后端不生成，避免引入 uuid 依赖
    doc_id: String,
    title: String,
    parent: Option<String>,
    icon: Option<String>,
}

#[derive(Deserialize)]
struct IdParams {
    id: String,
}

#[derive(Deserialize)]
struct RenameDocumentParams {
    id: String,
    title: String,
}

#[derive(Deserialize)]
struct MoveDocumentParams {
    id: String,
    parent: Option<String>,
}

#[derive(Deserialize)]
struct DocIdParams {
    doc_id: String,
}

/// 全文搜索参数（blocks.search）
#[derive(Deserialize)]
struct SearchParams {
    query: String,
    /// 限定文档（None = 跨整个知识库搜索）
    doc_id: Option<String>,
    /// 返回数量上限（默认 50）
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct CreateBlockParams {
    doc_id: String,
    block_id: String,
    block_type: Option<String>,
    content: Option<String>,
    /// 类型相关属性（heading.level / code_block.language / list.ordered / ...）
    #[serde(default)]
    properties: BlockProperties,
    /// 列表缩进级别（Markdown 语义；非列表块为 0）
    #[serde(default)]
    indent: u32,
    /// 排到指定兄弟块之后（优先级高于 before）
    after: Option<String>,
    /// 排到指定兄弟块之前
    before: Option<String>,
}

#[derive(Deserialize)]
struct UpdateBlockContentParams {
    doc_id: String,
    block_id: String,
    content: String,
}

/// 组合更新参数（convert / 结构变更用）：三者皆可选，按存在性应用
#[derive(Deserialize)]
struct UpdateBlockParams {
    doc_id: String,
    block_id: String,
    block_type: Option<String>,
    content: Option<String>,
    #[serde(default)]
    properties: Option<BlockProperties>,
}

#[derive(Deserialize)]
struct MoveBlockParams {
    doc_id: String,
    block_id: String,
    /// 排到指定兄弟块之后（优先级最高）
    after: Option<String>,
    /// 排到指定兄弟块之前
    before: Option<String>,
    /// 列表缩进级别（可选；重排的同时调整缩进）
    indent: Option<u32>,
}

#[derive(Deserialize)]
struct BlockIdParams {
    doc_id: String,
    block_id: String,
}

fn build_block(p: CreateBlockParams) -> Result<Block, AppError> {
    let now = now_epoch_millis();
    let bt = p.block_type.as_deref().unwrap_or("paragraph");
    let block_type: BlockType = serde_json::from_str(&format!("\"{bt}\""))
        .map_err(|e| AppError::BadRequest(format!("未知 block_type {bt}: {e}")))?;
    Ok(Block {
        block_id: p.block_id,
        block_type,
        properties: p.properties,
        content: p.content,
        ref_id: None,
        indent: p.indent,
        doc_id: p.doc_id,
        created: now.clone(),
        modified: now,
        author: "user:local".to_string(),
    })
}

/// 组装 Document（时间用 epoch millis 字符串，可比排序；author 默认 user:local）
fn build_document(p: CreateDocumentParams) -> Document {
    let now = now_epoch_millis();
    Document {
        doc_id: p.doc_id,
        title: p.title,
        icon: p.icon,
        file_ids: Vec::new(),
        tags: Vec::new(),
        parent_doc_id: p.parent,
        created: now.clone(),
        modified: now,
        author: "user:local".to_string(),
        permission: None,
    }
}

fn now_epoch_millis() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_default()
}

// ─── 辅助 ──────────────────────────────────────────────────────

fn build_config(r: CreateSessionReq) -> AgentConfig {
    let mut c = AgentConfig::default();
    if let Some(m) = r.model {
        c.model = m;
    }
    if let Some(t) = r.temperature {
        c.temperature = t;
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
