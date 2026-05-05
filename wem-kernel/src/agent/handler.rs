//! Agent HTTP Handler — Axum 路由处理
//!
//! 提供 Agent 的 REST API 端点。

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::sse::{Event, Sse};
use axum::Json;
use futures::Stream;
use serde::{Deserialize, Serialize};

use crate::agent::runtime::{AgentRuntime, ChatError, ResolvePermissionError, StartChatError, UpdateContextError};
use crate::agent::session::{AgentEvent, SessionConfig, UserContext};

// ─── 共享状态 ──────────────────────────────────────────────────

pub struct AgentState {
    pub runtime: Arc<AgentRuntime>,
    pub config_info: AgentConfigInfo,
}

/// 服务端 Agent 配置摘要（只读，不含敏感信息）
#[derive(Debug, Clone, Serialize)]
pub struct AgentConfigInfo {
    pub provider: String,
    pub model: String,
    pub max_tokens: u32,
    pub max_context_tokens: u32,
}

// ─── 请求/响应 DTO ─────────────────────────────────────────────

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
}

#[derive(Debug, Serialize)]
pub struct SessionListResp {
    pub sessions: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct ChatReq {
    pub message: String,
    pub request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PermissionDecisionReq {
    pub approved: bool,
}

#[derive(Debug, Deserialize)]
pub struct ChatMsgReq {
    pub message: String,
}

// ─── Handler 函数 ──────────────────────────────────────────────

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
    Json(SessionIdResp { session_id: id })
}

/// 读取服务端 Agent 配置（只读）
pub async fn get_config(
    State(state): State<Arc<AgentState>>,
) -> Json<AgentConfigInfo> {
    Json(state.config_info.clone())
}

pub async fn list_sessions(
    State(state): State<Arc<AgentState>>,
) -> Json<SessionListResp> {
    Json(SessionListResp {
        sessions: state.runtime.list_sessions(),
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
        Err(StartChatError::DuplicateRequestId) => {
            return Err(axum::http::StatusCode::CONFLICT);
        }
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
    Json(req): Json<PermissionDecisionReq>,
) -> Result<Json<serde_json::Value>, axum::http::StatusCode> {
    match state.runtime.resolve_permission(&id, req.approved).await {
        Ok(()) => Ok(Json(serde_json::json!({ "ok": true }))),
        Err(ResolvePermissionError::SessionNotFound) => Err(axum::http::StatusCode::NOT_FOUND),
        Err(ResolvePermissionError::NoPendingApproval) => Err(axum::http::StatusCode::CONFLICT),
        Err(ResolvePermissionError::ApprovalChannelClosed) => Err(axum::http::StatusCode::CONFLICT),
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

pub async fn chat_free(
    State(state): State<Arc<AgentState>>,
    Json(req): Json<ChatMsgReq>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, axum::http::StatusCode> {
    let rx = state
        .runtime
        .chat_free(req.message)
        .await
        .map_err(|e| match e {
            ChatError::Busy => axum::http::StatusCode::CONFLICT,
            ChatError::Internal => axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            _ => axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        })?;
    Ok(Sse::new(event_stream(rx, true)))
}

pub async fn chat_focus(
    State(state): State<Arc<AgentState>>,
    Path(task_id): Path<String>,
    Json(req): Json<ChatMsgReq>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, axum::http::StatusCode> {
    let rx = state
        .runtime
        .chat_focus(&task_id, req.message)
        .await
        .map_err(|e| match e {
            ChatError::Busy => axum::http::StatusCode::CONFLICT,
            ChatError::TaskNotFound => axum::http::StatusCode::NOT_FOUND,
            ChatError::Internal => axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        })?;
    Ok(Sse::new(event_stream(rx, true)))
}

// ─── Free 模式控制端点 ──────────────────────────────────────────

pub async fn abort_free(
    State(state): State<Arc<AgentState>>,
) -> Json<serde_json::Value> {
    let id = state.runtime.ensure_free_session_id();
    state.runtime.abort_session(&id);
    Json(serde_json::json!({ "ok": true }))
}

pub async fn resolve_free_permission(
    State(state): State<Arc<AgentState>>,
    Json(req): Json<PermissionDecisionReq>,
) -> Result<Json<serde_json::Value>, axum::http::StatusCode> {
    let id = state.runtime.ensure_free_session_id();
    match state.runtime.resolve_permission(&id, req.approved).await {
        Ok(()) => Ok(Json(serde_json::json!({ "ok": true }))),
        Err(ResolvePermissionError::SessionNotFound) => Err(axum::http::StatusCode::NOT_FOUND),
        Err(ResolvePermissionError::NoPendingApproval) => Err(axum::http::StatusCode::CONFLICT),
        Err(ResolvePermissionError::ApprovalChannelClosed) => Err(axum::http::StatusCode::CONFLICT),
    }
}

pub async fn update_free_context(
    State(state): State<Arc<AgentState>>,
    Json(ctx): Json<UserContext>,
) -> Result<Json<serde_json::Value>, axum::http::StatusCode> {
    let id = state.runtime.ensure_free_session_id();
    match state.runtime.update_user_context(&id, ctx).await {
        Ok(()) => Ok(Json(serde_json::json!({ "ok": true }))),
        Err(UpdateContextError::SessionNotFound) => Err(axum::http::StatusCode::NOT_FOUND),
    }
}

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
