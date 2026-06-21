//! Agent HTTP Handler — Axum 路由处理
//!
//! 将 AgentRuntime 的能力暴露为 HTTP API，支持 SSE 流式响应。
//!
//! ## API 路由
//!
//! | Method | Path | 说明 |
//! |--------|------|------|
//! | GET    | /agent/health | 健康检查 |
//! | GET    | /agent/config | 获取当前配置 |
//! | POST   | /agent/sessions | 创建会话 |
//! | GET    | /agent/sessions | 列出会话 |
//! | DELETE | /agent/sessions/:id | 销毁会话 |
//! | POST   | /agent/sessions/:id/chat | 发送消息（SSE 流式响应） |
//! | GET    | /agent/sessions/:id/events | 订阅会话事件（SSE） |
//! | POST   | /agent/sessions/:id/abort | 中止会话 |
//! | POST   | /agent/sessions/:id/permission | 审批工具调用权限 |
//! | PUT    | /agent/sessions/:id/context | 更新用户上下文 |

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::sse::{Event, Sse};
use axum::Json;
use futures::Stream;
use serde::{Deserialize, Serialize};

use wem_core::agent::runtime::{AgentRuntime, ResolvePermissionError, SetModeError, StartChatError, UpdateContextError};
use wem_core::agent::permission::{ApprovalDecision, PermissionMode};
use wem_core::agent::session::{AgentEvent, SessionConfig, SessionSummary, UserContext};

/// Axum 共享状态，持有 AgentRuntime 和配置信息
pub struct AgentState {
    pub runtime: Arc<AgentRuntime>,
    pub config_info: AgentConfigInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentConfigInfo {
    pub provider: String,
    pub model: String,
    pub max_tokens: u32,
    pub max_context_tokens: u32,
}

// ─── 请求/响应 DTO ─────────────────────────────────────────────
// Axum 路由函数的参数和返回值类型，通过 serde 自动序列化/反序列化。

#[derive(Debug, Deserialize)]
pub struct CreateSessionReq {
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub max_steps: Option<u32>,
    pub max_context_tokens: Option<u32>,
    pub system_prompt: Option<String>,
    pub working_dir: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
pub struct SessionIdResp {
    pub session_id: String,
    pub mode: PermissionMode,
}

#[derive(Debug, Serialize)]
pub struct SessionListResp {
    pub sessions: Vec<SessionSummary>,
}

#[derive(Debug, Deserialize)]
pub struct ChatReq {
    pub message: String,
    pub request_id: Option<String>,
}

// ─── Handler 函数 ──────────────────────────────────────────────
// 每个函数对应一个 API 路由，逻辑主要是调用 Runtime 方法并转换错误码。

pub async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "agent_ok" }))
}

pub async fn create_session(
    State(state): State<Arc<AgentState>>,
    Json(req): Json<CreateSessionReq>,
) -> Json<SessionIdResp> {
    let mut config = SessionConfig::default();
    if let Some(model) = req.model {
        config.model = model;
    }
    if let Some(temp) = req.temperature {
        config.temperature = temp;
    }
    if let Some(steps) = req.max_steps {
        config.max_steps = steps;
    }
    if let Some(ctx) = req.max_context_tokens {
        config.max_context_tokens = Some(ctx);
    }
    if let Some(prompt) = req.system_prompt {
        config.system_prompt_override = if prompt.is_empty() { None } else { Some(prompt) };
    }
    if let Some(dir) = req.working_dir {
        config.working_dir = std::path::PathBuf::from(dir);
    }
    if let Some(tools) = req.allowed_tools {
        config.allowed_tools = tools;
    }

    let id = state.runtime.create_session(config);
    let mode = state.runtime.permission_mode(&id).await.unwrap_or_default();
    Json(SessionIdResp { session_id: id, mode })
}

pub async fn get_config(
    State(state): State<Arc<AgentState>>,
) -> Json<AgentConfigInfo> {
    Json(state.config_info.clone())
}

pub async fn list_sessions(
    State(state): State<Arc<AgentState>>,
) -> Json<SessionListResp> {
    Json(SessionListResp {
        sessions: state.runtime.list_session_summaries(),
    })
}

pub async fn destroy_session(
    State(state): State<Arc<AgentState>>,
    Path(id): Path<String>,
) -> Json<serde_json::Value> {
    let ok = state.runtime.destroy_session(&id);
    Json(serde_json::json!({ "ok": ok }))
}

pub async fn chat(
    State(state): State<Arc<AgentState>>,
    Path(id): Path<String>,
    Json(req): Json<ChatReq>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, axum::http::StatusCode> {
    let rx = match state
        .runtime
        .start_chat_stream(&id, req.message, req.request_id)
        .await
    {
        Ok(rx) => rx,
        Err(StartChatError::SessionNotFound) => return Err(axum::http::StatusCode::NOT_FOUND),
        Err(StartChatError::SessionBusy) => return Err(axum::http::StatusCode::CONFLICT),
        Err(StartChatError::DuplicateRequestId) => return Err(axum::http::StatusCode::CONFLICT),
    };
    Ok(Sse::new(event_stream(rx, true)))
}

pub async fn events(
    State(state): State<Arc<AgentState>>,
    Path(id): Path<String>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, axum::http::StatusCode> {
    let rx = state
        .runtime
        .subscribe_events(&id)
        .ok_or(axum::http::StatusCode::NOT_FOUND)?;
    Ok(Sse::new(event_stream(rx, false)))
}

pub async fn abort_session(
    State(state): State<Arc<AgentState>>,
    Path(id): Path<String>,
) -> Json<serde_json::Value> {
    state.runtime.abort_session(&id);
    Json(serde_json::json!({ "ok": true }))
}

pub async fn resolve_permission(
    State(state): State<Arc<AgentState>>,
    Path(id): Path<String>,
    Json(decision): Json<ApprovalDecision>,
) -> Result<Json<serde_json::Value>, axum::http::StatusCode> {
    match state.runtime.resolve_permission(&id, decision).await {
        Ok(()) => Ok(Json(serde_json::json!({ "ok": true }))),
        Err(ResolvePermissionError::SessionNotFound) => Err(axum::http::StatusCode::NOT_FOUND),
        Err(ResolvePermissionError::NoPendingApproval) => Err(axum::http::StatusCode::CONFLICT),
        Err(ResolvePermissionError::ApprovalChannelClosed) => Err(axum::http::StatusCode::CONFLICT),
    }
}

#[derive(Debug, Deserialize)]
pub struct SetModeReq {
    pub mode: PermissionMode,
}

/// 切换 session 的权限模式（default / accept_edits / bypass）。
pub async fn set_permission_mode(
    State(state): State<Arc<AgentState>>,
    Path(id): Path<String>,
    Json(req): Json<SetModeReq>,
) -> Result<Json<serde_json::Value>, axum::http::StatusCode> {
    match state.runtime.set_permission_mode(&id, req.mode).await {
        Ok(()) => Ok(Json(serde_json::json!({ "ok": true }))),
        Err(SetModeError::SessionNotFound) => Err(axum::http::StatusCode::NOT_FOUND),
    }
}

pub async fn update_user_context(
    State(state): State<Arc<AgentState>>,
    Path(id): Path<String>,
    Json(ctx): Json<UserContext>,
) -> Result<Json<serde_json::Value>, axum::http::StatusCode> {
    match state.runtime.update_user_context(&id, ctx).await {
        Ok(()) => Ok(Json(serde_json::json!({ "ok": true }))),
        Err(UpdateContextError::SessionNotFound) => Err(axum::http::StatusCode::NOT_FOUND),
    }
}

/// 将 broadcast::Receiver 转换为 SSE 事件流。
///
/// - `break_on_terminal = true`：收到 Done/Error 后结束流（用于 chat 接口）
/// - `break_on_terminal = false`：持续监听（用于 events 订阅接口）
///
/// 如果接收端跟不上广播速度（Lagged），跳过溢出的事件继续运行。
fn event_stream(
    mut rx: tokio::sync::broadcast::Receiver<AgentEvent>,
    break_on_terminal: bool,
) -> impl Stream<Item = Result<Event, Infallible>> {
    async_stream::stream! {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let data = serde_json::to_string(&event).unwrap_or_default();
                    yield Ok(Event::default().data(data));
                    if break_on_terminal && matches!(event, AgentEvent::Done | AgentEvent::Error { .. }) {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    continue;
                }
                Err(_) => break,
            }
        }
    }
}
