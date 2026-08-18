//! chat_rooms.* / chat_room.* / agent.* / projects.* RPC handler —— 聊天室 / 聊天 / 权限 / 模型 / 统计 / 项目聚合
//!
//! 一个 method 一个 arm，参数 struct 就近定义（与 handler 同文件，改协议时不用跨文件跳）。

use serde::Deserialize;
use serde_json::{json, Value};

use wem_core::error::AppError;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::chat_room::{CreateChatRoomRequest, UserContext};

use super::{decode, push_chat, to_value, WsSink, WsState};

// ─── 参数类型 ────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ChatParams {
    chat_room_id: String,
    message: String,
    request_id: Option<String>,
}

#[derive(Deserialize)]
struct ResolvePermissionParams {
    chat_room_id: String,
    decision: ApprovalDecision,
}

#[derive(Deserialize)]
struct ChatRoomIdParams {
    chat_room_id: String,
}

#[derive(Deserialize)]
struct UpdateContextParams {
    chat_room_id: String,
    context: UserContext,
}

#[derive(Deserialize)]
struct SetModelParams {
    chat_room_id: String,
    model: String,
}

#[derive(Deserialize, Default)]
struct ListChatRoomsParams {
    /// workspace 过滤（项目目录绝对路径；None/空 = 全部房间）
    #[serde(default)]
    workspace: Option<String>,
}

// ─── 分发 ────────────────────────────────────────────────────────

/// method 总入口（dispatch 已剥掉各命名空间前缀）。
/// agent. 段在本文件处理（模型/统计等 agent 级信息），
/// chat_rooms. / chat_room. 段是房间生命周期与聊天。
pub(super) async fn handle(
    method: &str,
    params: &Value,
    state: &WsState,
    sink: &WsSink,
) -> Result<Value, AppError> {
    // ─── 聊天室生命周期（chat_rooms.*）────────────────────────
    if let Some(m) = method.strip_prefix("chat_rooms.") {
        return handle_chat_rooms(m, params, state).await;
    }
    // ─── 房间内操作（chat_room.*）─────────────────────────────
    if let Some(m) = method.strip_prefix("chat_room.") {
        return handle_chat_room(m, params, state, sink).await;
    }
    // ─── agent 级信息（agent.*：模型/统计/配置）───────────────
    let runtime = &state.agent.runtime;
    match method {
        "agent.model.list" => to_value(json!({ "models": runtime.list_models() })),
        "agent.stats" => to_value(runtime.stats()),
        "agent.config.get" => to_value(&*state.agent.config_info.read().expect("config_info lock poisoned")),
        // ─── 项目聚合（projects.*）─────────────────────────────
        "projects.list" => to_value(json!({ "projects": runtime.list_projects() })),
        _ => Err(AppError::BadRequest(format!("未知 method: {method}（METHOD_NOT_FOUND）"))),
    }
}

/// chat_rooms.<method>（房间生命周期）
async fn handle_chat_rooms(
    method: &str,
    params: &Value,
    state: &WsState,
) -> Result<Value, AppError> {
    let runtime = &state.agent.runtime;
    match method {
        "create" => {
            let r: CreateChatRoomRequest = decode(params)?;
            let id = runtime.create_chat_room(r.into());
            to_value(json!({ "chat_room_id": id }))
        }
        "list" => {
            let p: ListChatRoomsParams = decode(params).unwrap_or_default();
            let ws = p.workspace.as_deref().filter(|w| !w.is_empty());
            to_value(json!({ "chat_rooms": runtime.list_chat_room_summaries(ws) }))
        }
        "get" => {
            let p: ChatRoomIdParams = decode(params)?;
            runtime.load_chat_room(&p.chat_room_id);
            let room = runtime
                .get_chat_room(&p.chat_room_id)
                .ok_or_else(|| AppError::NotFound(format!("chat_room {}", p.chat_room_id)))?;
            let r = room.lock().await;
            to_value(json!({ "messages": r.messages }))
        }
        "destroy" => {
            let p: ChatRoomIdParams = decode(params)?;
            to_value(json!({ "ok": runtime.destroy_chat_room(&p.chat_room_id) }))
        }
        "set_model" => {
            let p: SetModelParams = decode(params)?;
            runtime
                .set_chat_room_model(&p.chat_room_id, p.model)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::BadRequest(format!(
            "未知 method: chat_rooms.{method}（METHOD_NOT_FOUND）"
        ))),
    }
}

/// chat_room.<method>（房间内操作：聊天 / 控制）
async fn handle_chat_room(
    method: &str,
    params: &Value,
    state: &WsState,
    sink: &WsSink,
) -> Result<Value, AppError> {
    let runtime = &state.agent.runtime;
    match method {
        "send" => {
            let p: ChatParams = decode(params)?;
            let runtime = runtime.clone();
            let sink = sink.clone();
            tokio::spawn(async move {
                push_chat(runtime, &p.chat_room_id, p.message, p.request_id, sink).await;
            });
            to_value(json!({ "ok": true }))
        }
        // 权限规则快照（/permissions：deny 组在前，组内按来源优先级）
        "permissions" => {
            let p: ChatRoomIdParams = decode(params)?;
            let rules = runtime
                .list_permissions(&p.chat_room_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "rules": rules }))
        }
        // 手动压缩（/compact：与自动压缩同一条管线）
        "compact" => {
            let p: ChatRoomIdParams = decode(params)?;
            runtime
                .force_compact(&p.chat_room_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        "resolve_permission" => {
            let p: ResolvePermissionParams = decode(params)?;
            runtime
                .resolve_permission(&p.chat_room_id, p.decision)
                .await
                .map_err(|e| AppError::Internal(format!("{e:?}")))?;
            to_value(json!({ "ok": true }))
        }
        "abort" => {
            let p: ChatRoomIdParams = decode(params)?;
            runtime.abort_chat_room(&p.chat_room_id);
            to_value(json!({ "ok": true }))
        }
        "update_context" => {
            let p: UpdateContextParams = decode(params)?;
            runtime
                .update_user_context(&p.chat_room_id, p.context)
                .await
                .map_err(|e| AppError::Internal(format!("{e:?}")))?;
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::BadRequest(format!(
            "未知 method: chat_room.{method}（METHOD_NOT_FOUND）"
        ))),
    }
}
