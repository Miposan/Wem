//! sessions.* / session.* / agent.* / projects.* RPC handler —— 会话 / 聊天 / 权限 / 模型 / 统计 / 项目聚合
//!
//! 一个 method 一个 arm，参数 struct 就近定义（与 handler 同文件，改协议时不用跨文件跳）。

use serde::Deserialize;
use serde_json::{Value, json};

use super::handler::{mask_api_key, restore_api_keys};

use wem_core::error::AppError;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::{CreateSessionRequest, UserContext};

use super::{WsSink, WsState, decode, push_chat, to_value};

// ─── 参数类型 ────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ChatParams {
    session_id: String,
    message: String,
    request_id: Option<String>,
    /// 忙时投递模式（缺省 follow_up）；空闲时忽略
    #[serde(default)]
    delivery: Option<wem_protocol::session::DeliveryMode>,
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
    /// 每问的答案（按 id 映射：选中索引 + 「其它」自由文本）；
    /// null = 用户放弃（按未回答处理）
    answers: Option<Vec<wem_protocol::event::QuestionAnswer>>,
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
struct SessionIdParams {
    session_id: String,
}

#[derive(Deserialize)]
struct UpdateContextParams {
    session_id: String,
    context: UserContext,
}

/// 会话模型设置（一个概念一个入口：模型与思考档位可一起或单独更新）。
/// model 省略 = 不改；thinking 三态：省略 = 不改、null = 恢复端点默认、
/// "off"/"low"/"medium"/"high" = 设档（非法值当场 BadRequest）。
#[derive(Deserialize)]
struct SetModelParams {
    session_id: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    thinking: Option<Option<String>>,
}

/// 双层 Option 反序列化：区分「字段缺失」（外层 None）与「显式 null」
/// （Some(None)）——serde 默认会把两者都坍缩成 None，三态语义就丢了。
fn double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(de).map(Some)
}

#[derive(Deserialize, Default)]
struct ListSessionsParams {
    /// workspace 过滤（项目目录绝对路径；None/空 = 全部会话）
    #[serde(default)]
    workspace: Option<String>,
}

// ─── 模型配置读写的辅助 ────────────────────────────────────────

// api_key 打码与还原（mask_api_key / restore_api_keys）已提升到 handler.rs，
// 与 audio_rpc 共用；表单语义见那边文档。

/// 从服务商拉取模型列表的探测参数（表单当前值；key 是打码值或新值）
#[derive(Deserialize)]
struct ProbeProvider {
    id: String,
    wire: wem_protocol::provider::WireApi,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
}

/// 已保存的 providers（读 wem.json；读不到按空列表处理）
fn saved_provider_infos() -> Vec<wem_protocol::provider::ProviderInfo> {
    let Ok(cfg) = crate::config_file::read_config_value() else {
        return Vec::new();
    };
    let Some(providers) = cfg.get("agent").and_then(|a| a.get("providers")).cloned() else {
        return Vec::new();
    };
    serde_json::from_value(providers).unwrap_or_default()
}

/// 表单值 + 已保存基底 → 实际探测用的 ProviderInfo。地址和协议用表单当前值
/// （所见即所测）；key 沿用打码还原语义：*** = 没改动（基底真 key 原样
/// 保留，fetch 时 api_key() 再做环境变量兜底）、空串 = 清除明文、其他 =
/// 新 key；自定义 headers 一律用基底的（表单不管 headers）。
fn resolve_probe_provider(
    form: &ProbeProvider,
    saved: &[wem_protocol::provider::ProviderInfo],
) -> wem_protocol::provider::ProviderInfo {
    let mut info = saved
        .iter()
        .find(|i| i.id == form.id)
        .cloned()
        .unwrap_or_else(|| wem_protocol::provider::ProviderInfo::blank(&form.id));
    info.id = form.id.clone();
    info.base_url = form.base_url.clone();
    info.wire = form.wire;
    match form.api_key.as_deref() {
        Some(k) if wem_protocol::config::is_masked_key(k) => {}
        Some(k) if !k.is_empty() => info.api_key = Some(k.to_string()),
        _ => info.api_key = None,
    }
    info
}

// ─── 分发 ────────────────────────────────────────────────────────

/// method 总入口（dispatch 已剥掉各命名空间前缀）。
/// agent. 段在本文件处理（模型/统计等 agent 级信息），
/// sessions. / session. 段是会话生命周期与聊天。
pub(super) async fn handle(
    method: &str,
    params: &Value,
    state: &WsState,
    sink: &WsSink,
) -> Result<Value, AppError> {
    // ─── 会话生命周期（sessions.*）────────────────────────
    if method.starts_with(wem_protocol::rpc::methods::SESSIONS_PREFIX) {
        return handle_sessions(method, params, state).await;
    }
    // ─── 会话内操作（session.*）─────────────────────────────
    if method.starts_with(wem_protocol::rpc::methods::SESSION_PREFIX) {
        return handle_session(method, params, state, sink).await;
    }
    // ─── agent 级信息（agent.*：模型/统计/配置）───────────────
    let hub = &state.daemon.session_manager;
    match method {
        wem_protocol::rpc::methods::AGENT_MODEL_LIST => to_value(json!({
            "models": hub.list_models(),
            "default_model": hub.default_model(),
        })),
        wem_protocol::rpc::methods::AGENT_STATS => to_value(hub.stats()),
        // 模型配置读（配置界面表单数据源；api_key 打码成 ***尾4，原文不外泄）
        wem_protocol::rpc::methods::AGENT_CONFIG_READ => {
            let mut value =
                crate::config_file::read_config_value().map_err(AppError::BadRequest)?;
            if let Some(providers) = value
                .get_mut("agent")
                .and_then(|a| a.get_mut("providers"))
                .and_then(|p| p.as_array_mut())
            {
                for p in providers.iter_mut() {
                    if let Some(k) = p.get_mut("api_key") {
                        mask_api_key(k);
                    }
                }
            }
            to_value(json!({ "agent": value.get("agent").cloned().unwrap_or(json!({})) }))
        }
        // 模型配置写（表单语义）：只覆盖 providers / default_model / max_tokens
        // 三个字段，文件里其余内容（hooks、mcp_servers 等手写配置）原样保留。
        // api_key 打码值（*** 开头）还原成旧值后原子落盘，主动热重载——
        // 配置错误当场回报给表单，不用等 watcher 防抖
        wem_protocol::rpc::methods::AGENT_CONFIG_WRITE => {
            #[derive(Deserialize)]
            struct WriteParams {
                agent: Value,
            }
            let p: WriteParams = decode(params)?;
            let mut full = crate::config_file::read_config_value().map_err(AppError::BadRequest)?;
            if !full.is_object() {
                return Err(AppError::BadRequest("配置文件根必须是 JSON 对象".into()));
            }
            let old_agent = full.get("agent").cloned().unwrap_or(json!({}));
            let mut new_agent = old_agent.clone();
            if let Some(providers) = p.agent.get("providers").cloned() {
                let mut providers = providers;
                if let Some(arr) = providers.as_array_mut() {
                    restore_api_keys(arr, &old_agent);
                }
                new_agent["providers"] = providers;
            }
            if let Some(m) = p.agent.get("default_model") {
                new_agent["default_model"] = m.clone();
            }
            if let Some(t) = p.agent.get("max_tokens") {
                new_agent["max_tokens"] = t.clone();
            }
            let Some(object) = full.as_object_mut() else {
                return Err(AppError::Internal("配置根节点不是 JSON 对象".into()));
            };
            object.insert("agent".into(), new_agent);
            crate::config_file::write_config_value(&full).map_err(AppError::BadRequest)?;
            let cfg = crate::config_file::read_config().map_err(AppError::BadRequest)?;
            let summary = hub.reload_config(&cfg).map_err(AppError::BadRequest)?;
            crate::config_file::commit_config(cfg);
            to_value(json!({
                "ok": true,
                "default_model": summary.default_model,
                "provider_count": summary.provider_count,
            }))
        }
        // 从服务商拉取模型列表（配置界面的「拉取」按钮）：用表单当前地址和
        // 协议探测（所见即所测），key 的打码值还原成已保存真值。拉取成功 =
        // 地址和 key 都配对了（兼作连接测试），失败人话错误带回表单
        wem_protocol::rpc::methods::AGENT_PROVIDER_MODELS => {
            #[derive(Deserialize)]
            struct ProbeParams {
                provider: ProbeProvider,
            }
            let p: ProbeParams = decode(params)?;
            let info = resolve_probe_provider(&p.provider, &saved_provider_infos());
            let models = wem_core::agent::provider::discovery::fetch_model_list(&info)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "models": models }))
        }
        // daemon 版本（git 短哈希 + dirty 标记）；客户端连接时对比自己的，
        // 不一致说明 daemon 是没重启的旧版
        wem_protocol::rpc::methods::SERVER_INFO => to_value(json!({
            "version": wem_protocol::GIT_VERSION,
            "protocol_version": wem_protocol::jsonrpc::PROTOCOL_VERSION,
        })),
        // 子 agent 存档消息流（二级视图数据源；只投影 Message 事件）
        wem_protocol::rpc::methods::AGENT_LOG => {
            #[derive(Deserialize)]
            struct LogParams {
                agent_id: String,
                #[serde(default = "default_log_limit")]
                limit: usize,
            }
            fn default_log_limit() -> usize {
                200
            }
            let p: LogParams = decode(params)?;
            let messages = hub.agent_log(&p.agent_id, p.limit).unwrap_or_default();
            to_value(json!({ "messages": messages }))
        }
        wem_protocol::rpc::methods::AGENT_HISTORY => {
            #[derive(Deserialize)]
            struct HistoryParams {
                session_id: String,
                agent_id: String,
                #[serde(default)]
                cursor: Option<String>,
                #[serde(default = "default_history_limit")]
                limit: usize,
            }
            fn default_history_limit() -> usize {
                100
            }
            let p: HistoryParams = decode(params)?;
            let page = hub
                .agent_history(&p.session_id, &p.agent_id, p.cursor.as_deref(), p.limit)
                .await
                .ok_or_else(|| {
                    AppError::NotFound(format!("agent {}:{}", p.session_id, p.agent_id))
                })?;
            to_value(page)
        }
        wem_protocol::rpc::methods::AGENT_CONTEXT => {
            #[derive(Deserialize)]
            struct ContextParams {
                session_id: String,
                agent_id: String,
            }
            let p: ContextParams = decode(params)?;
            let session = hub
                .get_session(&p.session_id)
                .ok_or_else(|| AppError::NotFound(format!("session {}", p.session_id)))?;
            let inspection = session
                .context_inspection(&p.agent_id)
                .await
                .ok_or_else(|| {
                    AppError::NotFound(format!("agent {}:{}", p.session_id, p.agent_id))
                })?;
            to_value(inspection)
        }
        // 取消运行中的子 agent
        wem_protocol::rpc::methods::AGENT_CANCEL => {
            #[derive(Deserialize)]
            struct CancelParams {
                session_id: String,
                agent_id: String,
            }
            let p: CancelParams = decode(params)?;
            hub.cancel_sub_agent(&p.session_id, &p.agent_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        // ─── 项目聚合（projects.*）与工作区信息 ────────────────
        wem_protocol::rpc::methods::PROJECTS_LIST => {
            to_value(json!({ "projects": hub.list_projects() }))
        }
        // 工作区信息（项目名 + git 状态）：采集只在内核做一份，客户端展示用
        //（客户端不再自己跑 git——界面里没有业务）
        wem_protocol::rpc::methods::WORKSPACE_INFO => {
            #[derive(Deserialize)]
            struct WorkspaceParams {
                dir: String,
            }
            let p: WorkspaceParams = decode(params)?;
            let path = std::path::PathBuf::from(&p.dir);
            // git 是子进程调用：挪到阻塞线程，不占 runtime
            let (name, (branch, dirty)) = tokio::task::spawn_blocking(move || {
                (
                    wem_core::project::project_name(&path),
                    wem_core::project::git_status(&path),
                )
            })
            .await
            .map_err(|e| AppError::Internal(format!("工作区信息采集失败: {e}")))?;
            to_value(json!({ "name": name, "git_branch": branch, "git_dirty": dirty }))
        }
        _ => Err(AppError::BadRequest(format!(
            "未知 method: {method}（METHOD_NOT_FOUND）"
        ))),
    }
}

/// sessions.<method>（会话生命周期）
async fn handle_sessions(method: &str, params: &Value, state: &WsState) -> Result<Value, AppError> {
    let hub = &state.daemon.session_manager;
    match method {
        wem_protocol::rpc::methods::SESSIONS_CREATE => {
            let r: CreateSessionRequest = decode(params)?;
            let mut config: wem_protocol::session::AgentConfig = r.into();
            // 会话默认值（wem.json [agent] 启动快照；会话级未显式指定时填）
            {
                let defaults = state
                    .daemon
                    .agent_defaults
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                if config.fallback_model.is_none() {
                    config.fallback_model = defaults.fallback_model.clone();
                }
                if config.budget_tokens.is_none() {
                    config.budget_tokens = defaults.budget_tokens;
                }
            }
            let id = hub.create_session(config).map_err(AppError::Internal)?;
            to_value(json!({ "session_id": id }))
        }
        wem_protocol::rpc::methods::SESSIONS_LIST => {
            let p: ListSessionsParams = decode(params).unwrap_or_default();
            let ws = p.workspace.as_deref().filter(|w| !w.is_empty());
            to_value(json!({ "sessions": hub.list_session_summaries(ws) }))
        }
        wem_protocol::rpc::methods::SESSIONS_UNLOAD => {
            let p: SessionIdParams = decode(params)?;
            to_value(json!({ "ok": hub.unload_session(&p.session_id).await }))
        }
        wem_protocol::rpc::methods::SESSIONS_DESTROY => {
            let p: SessionIdParams = decode(params)?;
            to_value(json!({ "ok": hub.destroy_session(&p.session_id).await }))
        }
        wem_protocol::rpc::methods::SESSIONS_SET_MODEL => {
            let p: SetModelParams = decode(params)?;
            if p.model.is_none() && p.thinking.is_none() {
                return Err(AppError::BadRequest(
                    "set_model 需要至少携带 model 或 thinking 之一".into(),
                ));
            }
            if let Some(Some(v)) = &p.thinking
                && !matches!(v.as_str(), "off" | "low" | "medium" | "high")
            {
                return Err(AppError::BadRequest(format!(
                    "thinking 取值仅限 off/low/medium/high（收到 '{v}'）"
                )));
            }
            if let Some(m) = &p.model {
                hub.set_session_model(&p.session_id, m.clone())
                    .await
                    .map_err(AppError::BadRequest)?;
            }
            if let Some(t) = p.thinking {
                hub.set_session_thinking(&p.session_id, t)
                    .await
                    .map_err(AppError::BadRequest)?;
            }
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::BadRequest(format!(
            "未知 method: sessions.{method}（METHOD_NOT_FOUND）"
        ))),
    }
}

/// session.<method>（会话内操作：聊天 / 控制）
async fn handle_session(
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
        // 权限规则快照（/permissions：deny 组在前，组内按来源优先级）
        wem_protocol::rpc::methods::SESSION_PERMISSIONS => {
            let p: SessionIdParams = decode(params)?;
            let rules = hub
                .list_permissions(&p.session_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "rules": rules }))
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
                .ok_or_else(|| AppError::BadRequest("会话不存在".to_string()))?;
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
                .ok_or_else(|| AppError::BadRequest("会话不存在".to_string()))?;
            to_value(json!({ "points": points }))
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
            to_value(json!({ "output": output }))
        }
        // 撤回排队输入（排队消息的可编辑回退；与入队/销账同一事件账本）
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
                .ok_or_else(|| AppError::BadRequest("会话不存在".to_string()))?;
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
            hub.resolve_question(&p.session_id, p.answers)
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
        // 会话全景（主 agent + 子 agent + 后台 bash；/agents 数据源）
        wem_protocol::rpc::methods::SESSION_ROSTER => {
            let p: SessionIdParams = decode(params)?;
            let roster = hub
                .session_roster(&p.session_id)
                .await
                .ok_or_else(|| AppError::NotFound(format!("session {}", p.session_id)))?;
            to_value(json!({ "roster": roster }))
        }
        wem_protocol::rpc::methods::SESSION_VIEW => {
            let p: SessionIdParams = decode(params)?;
            let view = hub
                .session_view(&p.session_id)
                .await
                .ok_or_else(|| AppError::NotFound(format!("session {}", p.session_id)))?;
            to_value(view)
        }
        _ => Err(AppError::BadRequest(format!(
            "未知 method: session.{method}（METHOD_NOT_FOUND）"
        ))),
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_and_restore_roundtrip() {
        let mut v = json!("sk-abcdef123456");
        mask_api_key(&mut v);
        assert_eq!(v, json!("***3456"));

        let old = json!({ "providers": [ { "id": "p1", "api_key": "sk-real" } ] });

        // 没改（打码值传回）→ 还原成旧 key
        let mut ps = vec![json!({ "id": "p1", "api_key": "***real" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps[0]["api_key"], json!("sk-real"));

        // 清空 → null（改用 env_key）
        let mut ps = vec![json!({ "id": "p1", "api_key": "" })];
        restore_api_keys(&mut ps, &old);
        assert!(ps[0]["api_key"].is_null());

        // 新 key 原样保留
        let mut ps = vec![json!({ "id": "p1", "api_key": "sk-new" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps[0]["api_key"], json!("sk-new"));

        // 旧文件里没有该 provider：打码值 → 移除字段
        let mut ps = vec![json!({ "id": "p2", "api_key": "***xxxx" })];
        restore_api_keys(&mut ps, &old);
        assert!(ps[0]["api_key"].is_null());
    }

    #[test]
    fn set_model_params_distinguishes_null_from_missing() {
        // 缺失 thinking = 不改（外层 None）
        let p: SetModelParams =
            serde_json::from_value(json!({ "session_id": "s", "model": "m" })).unwrap();
        assert_eq!(p.model.as_deref(), Some("m"));
        assert!(p.thinking.is_none());
        // 显式 null = 恢复默认（Some(None)）——serde 默认会坍缩，double_option 保住三态
        let p: SetModelParams =
            serde_json::from_value(json!({ "session_id": "s", "thinking": null })).unwrap();
        assert_eq!(p.thinking, Some(None));
        // 设档 = Some(Some(档位))
        let p: SetModelParams =
            serde_json::from_value(json!({ "session_id": "s", "thinking": "high" })).unwrap();
        assert_eq!(p.thinking, Some(Some("high".into())));
    }

    fn probe(id: &str, key: &str) -> ProbeProvider {
        serde_json::from_value(json!({
            "id": id, "wire": "responses",
            "base_url": "https://form.example.com", "api_key": key
        }))
        .unwrap()
    }

    #[test]
    fn resolve_probe_provider_merges_form_and_saved() {
        use wem_protocol::provider::ProviderInfo;
        let saved = vec![ProviderInfo {
            base_url: "https://saved.example.com".into(),
            api_key: Some("sk-real".into()),
            env_key: Some("SOME_KEY".into()),
            ..ProviderInfo::blank("deepseek")
        }];

        // 打码 key（未修改）→ 基底真 key；地址/协议用表单值
        let info = resolve_probe_provider(&probe("deepseek", "***real"), &saved);
        assert_eq!(info.api_key, Some("sk-real".into()));
        assert_eq!(info.env_key, Some("SOME_KEY".into()));
        assert_eq!(info.base_url, "https://form.example.com");

        // 新 key → 明文覆盖（env_key 兜底链保留）
        let info = resolve_probe_provider(&probe("deepseek", "sk-new"), &saved);
        assert_eq!(info.api_key, Some("sk-new".into()));

        // 空串 → 清明文，env_key 兜底仍生效
        let info = resolve_probe_provider(&probe("deepseek", ""), &saved);
        assert_eq!(info.api_key, None);
        assert_eq!(info.env_key, Some("SOME_KEY".into()));

        // 表单里没传 api_key（None）→ 同空串语义
        let mut p = probe("deepseek", "x");
        p.api_key = None;
        let info = resolve_probe_provider(&p, &saved);
        assert_eq!(info.api_key, None);

        // 未保存过的新 provider → 零值基底，key 原样
        let info = resolve_probe_provider(&probe("brand-new", "sk-1"), &saved);
        assert_eq!(info.id, "brand-new");
        assert_eq!(info.api_key, Some("sk-1".into()));
        assert_eq!(info.env_key, None);
    }
}
