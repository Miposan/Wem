//! session.*：会话内的操作——聊天、审批与提问、回退、任务、检索、上下文。

use serde::Deserialize;
use serde_json::{Value, json};

use wem_protocol::agent::context::UserContext;
use wem_protocol::agent::permission::ApprovalDecision;

use crate::error::AppError;
use crate::ws::{WsSink, WsState, decode, push_chat, to_value};

use super::SessionIdParams;

#[derive(Deserialize)]
struct ChatParams {
    session_id: String,
    message: String,
    request_id: Option<String>,
    /// 忙时投递模式（缺省 follow_up）；空闲时忽略
    #[serde(default)]
    delivery: Option<wem_protocol::agent::run::DeliveryMode>,
    /// 图片附件路径（多模态输入；daemon 物化进会话数据目录）
    #[serde(default)]
    attachments: Vec<String>,
}

#[derive(Deserialize)]
struct ResolvePermissionParams {
    session_id: String,
    /// PermissionRequired 事件里的全局唯一审批 id
    approval_id: String,
    decision: ApprovalDecision,
}

/// 发给指定子 agent（TUI 观察子 agent 时的输入；agent_id 可传 id 或名字）
#[derive(Deserialize)]
struct SendToSubAgentParams {
    session_id: String,
    agent_id: String,
    message: String,
}

#[derive(Deserialize)]
struct ResolveQuestionParams {
    session_id: String,
    /// 提问回执：每问的答案（按 id 映射：选中索引 + 「其它」自由文本）
    /// 加上结束原因（用户作答 / 超时自动继续 / 用户放弃）
    reply: wem_protocol::agent::event::QuestionReply,
}

#[derive(Deserialize)]
struct RewindParams {
    session_id: String,
    /// 快照点 id（session.snapshots 列表里的 id）
    point: String,
}

#[derive(Deserialize)]
struct RewindConversationParams {
    session_id: String,
    /// session.rewind_points 返回的 opaque id
    point_id: String,
    #[serde(default)]
    reason: Option<String>,
}

/// 撤回排队输入（Alt+↑ 取回编辑）
#[derive(Deserialize)]
struct DequeueParams {
    session_id: String,
    /// 入队事件（InputQueued）的 id
    id: String,
}

#[derive(Deserialize)]
struct TaskIdParams {
    session_id: String,
    /// 任务登记 id（roster 的 tasks 或 task_list 里的 id）
    task_id: String,
    /// 输出读取起点（字符偏移；None = 从头，首拉用）
    #[serde(default)]
    offset: Option<usize>,
}

#[derive(Deserialize)]
struct ListFilesParams {
    session_id: String,
    /// 子目录（相对工作目录；缺省 = 工作目录本身一层）
    #[serde(default)]
    dir: Option<String>,
}

#[derive(Deserialize)]
struct SearchParams {
    session_id: String,
    query: String,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct UpdateContextParams {
    session_id: String,
    context: UserContext,
}

/// session.<method>（会话内操作：聊天 / 控制）
pub(super) async fn handle_session(
    method: &str,
    params: &Value,
    state: &WsState,
    sink: &WsSink,
) -> Result<Value, AppError> {
    let hub = &state.daemon.session_manager;
    match method {
        wem_protocol::rpc::methods::SESSION_SEND => {
            let p: ChatParams = decode(params)?;
            let hub = hub.clone();
            let sink = sink.clone();
            tokio::spawn(async move {
                push_chat(
                    hub,
                    &p.session_id,
                    p.message,
                    p.request_id,
                    p.delivery,
                    p.attachments,
                    sink,
                )
                .await;
            });
            to_value(json!({ "ok": true }))
        }
        // 发给指定子 agent（TUI 观察子 agent 时的输入；与模型 send_to_sub_agent 同一落地路径）
        wem_protocol::rpc::methods::SESSION_SEND_TO_SUB_AGENT => {
            let p: SendToSubAgentParams = decode(params)?;
            hub.send_to_sub_agent(&p.session_id, &p.agent_id, &p.message)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        // 权限快照（/permissions：规则 deny 组在前、组内按来源优先级 + bypass 开关）
        wem_protocol::rpc::methods::SESSION_PERMISSIONS => {
            let p: SessionIdParams = decode(params)?;
            let snapshot = hub
                .list_permissions(&p.session_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(snapshot)
        }
        // 手动压缩（/compact：与自动压缩同一条管线）
        wem_protocol::rpc::methods::SESSION_COMPACT => {
            let p: SessionIdParams = decode(params)?;
            hub.force_compact(&p.session_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        // 编辑快照点列表（/rewind 的列表数据源；时间倒序）
        wem_protocol::rpc::methods::SESSION_SNAPSHOTS => {
            let p: SessionIdParams = decode(params)?;
            let list = hub
                .list_snapshots(&p.session_id)
                .await
                .ok_or_else(|| AppError::NotFound("会话不存在".to_string()))?;
            let items: Vec<serde_json::Value> = list
                .into_iter()
                .map(|(id, m)| {
                    json!({
                        "id": id,
                        "created_at": m.created_at,
                        "files": m.files.iter()
                            .map(|f| json!({ "path": f.path, "size": f.size }))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect();
            to_value(json!({ "snapshots": items }))
        }
        // 撤销到快照点（/rewind 的执行端）
        wem_protocol::rpc::methods::SESSION_REWIND => {
            let p: RewindParams = decode(params)?;
            let restored = hub
                .rewind_to_snapshot(&p.session_id, &p.point)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "restored": restored }))
        }
        // 统一回退点列表：有效消息边界 + 可绑定的编辑快照
        wem_protocol::rpc::methods::SESSION_REWIND_POINTS => {
            let p: SessionIdParams = decode(params)?;
            let points = hub
                .list_rewind_points(&p.session_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(wem_protocol::agent::rewind::RewindPointsResponse { points })
        }
        // 对话回退；snapshot_point 存在时同一事务序列里恢复文件
        wem_protocol::rpc::methods::SESSION_REWIND_CONVERSATION => {
            let p: RewindConversationParams = decode(params)?;
            hub.rewind_conversation(
                &p.session_id,
                &p.point_id,
                p.reason.as_deref().unwrap_or("user rewind"),
            )
            .await
            .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        // 终止长任务（/agents 面板；与模型侧 task_terminate 同一入口）
        wem_protocol::rpc::methods::SESSION_TASK_TERMINATE => {
            let p: TaskIdParams = decode(params)?;
            let stopped = hub
                .terminate_task(&p.session_id, &p.task_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "stopped": stopped }))
        }
        // 读长任务输出（/agents 面板；与模型侧 task_output 同一入口）
        wem_protocol::rpc::methods::SESSION_TASK_OUTPUT => {
            let p: TaskIdParams = decode(params)?;
            let output = hub
                .read_task_output(&p.session_id, &p.task_id, p.offset)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(&output)
        }
        // 清空会话（/clear：写 Cleared 边界，历史仍可回退）
        wem_protocol::rpc::methods::SESSION_CLEAR => {
            let p: SessionIdParams = decode(params)?;
            hub.clear_conversation(&p.session_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::SESSION_DEQUEUE => {
            let p: DequeueParams = decode(params)?;
            let text = hub
                .dequeue_input(&p.session_id, &p.id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "text": text }))
        }
        // 会话内历史检索（/search）
        wem_protocol::rpc::methods::SESSION_SEARCH => {
            let p: SearchParams = decode(params)?;
            let hits = hub
                .search_history(&p.session_id, &p.query, p.limit.unwrap_or(30))
                .await
                .ok_or_else(|| AppError::NotFound("会话不存在".to_string()))?;
            to_value(json!({ "hits": hits }))
        }
        // 内置命令表（补全/帮助的单一来源；Web / VSCode 消费，TUI 用同源常量）
        wem_protocol::rpc::methods::SESSION_COMMANDS => {
            let list: Vec<serde_json::Value> = wem_protocol::commands::BUILTIN_COMMANDS
                .iter()
                .map(|c| json!({ "name": c.name, "desc": c.desc }))
                .collect();
            to_value(json!({ "commands": list }))
        }
        // 列工作目录内容（webview 的 @ 文件候选数据源；形状对齐桌面端 fs:readdir）
        wem_protocol::rpc::methods::SESSION_LIST_FILES => {
            let p: ListFilesParams = decode(params)?;
            let entries = hub
                .list_files(&p.session_id, p.dir.as_deref())
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "entries": entries }))
        }
        wem_protocol::rpc::methods::SESSION_RESOLVE_PERMISSION => {
            let p: ResolvePermissionParams = decode(params)?;
            hub.resolve_permission(&p.session_id, &p.approval_id, p.decision)
                .await
                .map_err(|e| {
                    AppError::BadRequest(format!(
                        "审批 ID 不存在、已处理或不属于该会话：{}（{e}）",
                        p.approval_id
                    ))
                })?;
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::SESSION_RESOLVE_QUESTION => {
            let p: ResolveQuestionParams = decode(params)?;
            hub.resolve_question(&p.session_id, p.reply)
                .await
                .map_err(|e| AppError::Internal(format!("{e}")))?;
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::SESSION_ABORT => {
            let p: SessionIdParams = decode(params)?;
            hub.abort_session(&p.session_id)
                .await
                .map_err(AppError::Internal)?;
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::SESSION_UPDATE_CONTEXT => {
            let p: UpdateContextParams = decode(params)?;
            hub.update_user_context(&p.session_id, p.context)
                .await
                .map_err(|e| AppError::Internal(format!("{e}")))?;
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::MethodNotFound(format!("未知 method: {method}"))),
    }
}
