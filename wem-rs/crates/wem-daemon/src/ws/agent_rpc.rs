//! `agent.*` RPC handler —— 会话 / 聊天 / 权限 / 模型 / 统计
//!
//! 一个 method 一个 arm，参数 struct 就近定义（与 handler 同文件，改协议时不用跨文件跳）。

use serde::Deserialize;
use serde_json::{json, Value};

use wem_core::error::AppError;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::{CreateSessionRequest, UserContext};

use super::{decode, push_chat, to_value, WsSink, WsState};

// ─── 参数类型 ────────────────────────────────────────────────────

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

// ─── 分发 ────────────────────────────────────────────────────────

/// `agent.<method>` 的 handler 入口（dispatch 已剥掉 `agent.` 前缀）。
/// `sink` 供 agent.chat 的流式推送 task 使用。
pub(super) async fn handle(
    method: &str,
    params: &Value,
    state: &WsState,
    sink: &WsSink,
) -> Result<Value, AppError> {
    let runtime = &state.agent.runtime;
    match method {
        // ─── 会话生命周期 ──────────────────────────────────────
        "sessions.create" => {
            let r: CreateSessionRequest = decode(params)?;
            let sid = runtime.create_session(r.into());
            to_value(json!({ "session_id": sid }))
        }
        "sessions.list" => to_value(json!({ "sessions": runtime.list_session_summaries(None) })),
        "sessions.get" => {
            let p: SessionIdParams = decode(params)?;
            let session = runtime
                .get_session(&p.session_id)
                .ok_or_else(|| AppError::NotFound(format!("session {}", p.session_id)))?;
            let s = session.lock().await;
            to_value(json!({ "messages": s.messages }))
        }
        "sessions.destroy" => {
            let p: SessionIdParams = decode(params)?;
            to_value(json!({ "ok": runtime.destroy_session(&p.session_id) }))
        }
        "sessions.set_model" => {
            let p: SetModelParams = decode(params)?;
            runtime
                .set_session_model(&p.session_id, p.model)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }

        // ─── 聊天 / 控制 ───────────────────────────────────────
        "chat" => {
            let p: ChatParams = decode(params)?;
            let runtime = runtime.clone();
            let sink = sink.clone();
            tokio::spawn(async move {
                push_chat(runtime, &p.session_id, p.message, p.request_id, sink).await;
            });
            to_value(json!({ "ok": true }))
        }
        "resolve_permission" => {
            let p: ResolvePermissionParams = decode(params)?;
            runtime
                .resolve_permission(&p.session_id, p.decision)
                .await
                .map_err(|e| AppError::Internal(format!("{e:?}")))?;
            to_value(json!({ "ok": true }))
        }
        "abort" => {
            let p: SessionIdParams = decode(params)?;
            runtime.abort_session(&p.session_id);
            to_value(json!({ "ok": true }))
        }
        "update_context" => {
            let p: UpdateContextParams = decode(params)?;
            runtime
                .update_user_context(&p.session_id, p.context)
                .await
                .map_err(|e| AppError::Internal(format!("{e:?}")))?;
            to_value(json!({ "ok": true }))
        }

        // ─── 信息查询 ──────────────────────────────────────────
        "config.get" => to_value(&state.agent.config_info),
        "model.list" => to_value(json!({ "models": runtime.list_models() })),
        "stats" => to_value(runtime.stats()),

        _ => Err(AppError::BadRequest(format!("未知 method: agent.{method}（METHOD_NOT_FOUND）"))),
    }
}
