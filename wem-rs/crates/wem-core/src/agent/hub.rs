//! AgentHub — daemon 顶层的 agent 执行中枢
//!
//! 编排器：管理会话（Session）生命周期、权限审批、事件订阅、AgentLoop 启动。
//! 不关心上层是 WS、HTTP 还是 CLI。
//!
//! 命名：AgentRuntime 管单会话的运行时状态；AgentHub 管 daemon 全局编排
//! （SessionManager + 模型注册表 + 工具注册表 + hooks + 统计）。

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use tokio::sync::{broadcast, Mutex};

use wem_protocol::event::{AgentEvent, AgentState};
use wem_protocol::config::Config;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::AgentConfig;

use crate::agent::runtime::loop_runner::{AgentLoop, PersistFn};
use crate::agent::provider::ModelRegistry;
use crate::agent::session::events::SessionEvent;
use crate::agent::runtime::AgentRuntime;
use crate::agent::session::{RosterEntry, SessionManager, SessionRoster};
use crate::agent::tools::ToolRegistry;

// 默认上下文窗口上限在 wem-protocol::context（窗口是模型属性，
// 会话不持有；每轮按「模型声明 > 默认」解析，见 loop_runner）

/// 顶层编排器（daemon 持有一个实例）
///
/// registry 与 hooks 是共享可替换状态（RwLock）：reload_config 原地换新，
/// AgentLoop 持同一 Arc，正在跑的 run 下一轮 loop 即用新配置（当前轮不中断）。
pub struct AgentHub {
    pub(crate) session_manager: Arc<SessionManager>,
    pub(crate) registry: Arc<RwLock<ModelRegistry>>,
    pub(crate) tools: Arc<ToolRegistry>,
    pub(crate) hooks: Arc<RwLock<crate::agent::hooks::HookEngine>>,
    pub(crate) stats: Arc<crate::agent::stats::AgentStats>,
    /// 子 agent 并发上限（到顶 spawn_agent 报错；reload_config 更新）
    pub(crate) max_sub_agents: RwLock<usize>,
    /// 子 agent 空闲多久自动休眠（秒；checkpoint 到磁盘释放内存；热重载）
    pub(crate) idle_timeout_secs: RwLock<u64>,
}

impl AgentHub {
    pub fn new(
        session_manager: Arc<SessionManager>,
        registry: ModelRegistry,
        tools: Arc<ToolRegistry>,
        hooks: crate::agent::hooks::HookEngine,
        max_sub_agents: usize,
        idle_timeout_secs: u64,
    ) -> Self {
        Self {
            session_manager,
            registry: Arc::new(RwLock::new(registry)),
            tools,
            hooks: Arc::new(RwLock::new(hooks)),
            stats: Arc::new(crate::agent::stats::AgentStats::new()),
            max_sub_agents: RwLock::new(max_sub_agents),
            idle_timeout_secs: RwLock::new(idle_timeout_secs),
        }
    }

    /// 热重载 agent 配置：读配置 → 重建 providers/registry/hooks → 全部成功才提交。
    /// 两阶段提交：全局配置快照与 registry/hooks 同批替换——任一步失败全部保留旧态
    /// （避免「全局新配置 + 运行时旧状态」的分裂）。
    /// 生效语义：下一轮 loop（正在跑的 loop 不中断）。
    /// 不在热更范围（重启生效）：MCP 连接与工具集、server 绑定、数据库路径。
    /// 热重载：调用方（daemon 的 config_watcher / 配置写 RPC）读好配置传入，
    /// core 不自己读文件——配置文件的读取是 daemon 的职责
    pub fn reload_config(&self, cfg: &Config) -> Result<ReloadSummary, String> {
        let providers = crate::agent::provider::build_from_config(&cfg.agent)?;
        let registry = ModelRegistry::from_providers(providers, cfg.agent.default_model.clone());
        let summary = ReloadSummary {
            default_model: registry.default_model().to_string(),
            default_provider: registry.default().info.id.clone(),
            provider_count: registry.provider_count(),
            max_tokens: cfg.agent.max_tokens,
        };
        let hooks = crate::agent::hooks::HookEngine::new(cfg.agent.hooks.clone());
        // 提交阶段（构建全成之后才开始动状态）
        *self.registry.write().expect("registry lock poisoned") = registry;
        *self.hooks.write().expect("hooks lock poisoned") = hooks;
        *self.max_sub_agents.write().expect("max_sub_agents lock poisoned") = cfg.agent.max_sub_agents;
        *self.idle_timeout_secs.write().expect("idle_timeout_secs lock poisoned") = cfg.agent.idle_timeout_secs;
        Ok(summary)
    }

    // ─── 会话管理 ─────────────────────────────────────────────

    pub fn create_session(&self, mut config: AgentConfig) -> String {
        if config.allowed_tools.is_empty() {
            config.allowed_tools = self.tools.all_names();
        } else {
            let mut seen = HashSet::new();
            config.allowed_tools.retain(|name| seen.insert(name.clone()));
        }
        self.session_manager.create_session(config)
    }

    /// 惰性装载会话（resume：不在内存则从事件流派生）
    pub fn load_session(&self, id: &str) -> bool {
        self.session_manager.load_session(id)
    }

    pub fn list_session_summaries(&self, workspace: Option<&str>) -> Vec<wem_protocol::session::SessionSummary> {
        self.session_manager.list_session_summaries(workspace)
    }

    /// 项目聚合列表（projects.list：distinct workspace 按最近活跃倒序）
    pub fn list_projects(&self) -> Vec<wem_protocol::project::ChatRoom> {
        self.session_manager.list_projects()
    }

    pub fn destroy_session(&self, id: &str) -> bool {
        self.session_manager.destroy_session(id)
    }

    pub fn get_runtime(&self, id: &str) -> Option<Arc<Mutex<AgentRuntime>>> {
        self.session_manager.get_runtime(id)
    }

    /// 会话消息投影（session.get RPC 用）：从主 agent 的内存上下文取，
    /// 剥掉来源标记。会话未激活时先装载（load 幂等）
    pub async fn session_messages(&self, id: &str) -> Option<Vec<wem_protocol::message::Message>> {
        self.load_session(id);
        let rt = self.get_runtime(id)?;
        let cm = rt.lock().await.context_manager.clone();
        let cm = cm.lock().await;
        Some(cm.context_messages())
    }

    /// 会话编队枚举（全景视图的数据源，见 02 fork 章「编队登记与会话全景」）：
    /// 名下执行单元一览——主 agent 状态 + Sub agent（fork/派发，随实施填充）
    /// + 后台 bash（登记表）。不装载会话（快照语义：不在内存 = 无主 agent 运行态）
    pub async fn session_roster(&self, id: &str) -> Option<SessionRoster> {
        let session = self.session_manager.get_session(id)?;
        // 内存部分（主 agent + Sub 注册）由会话对象自己给
        let mut roster = session.roster().await;
        // 后台 bash 的登记在表里，这里补齐（会话对象不碰 DB）
        roster.background_bash = self.tools.background_manager()
            .list_rows_by_session(id)
            .into_iter()
            .map(|row| RosterEntry {
                id: row.id,
                summary: row.summary,
                status: row.status,
            })
            .collect();
        Some(roster)
    }

    /// 子 agent 的存档消息流（agent_log RPC 用）：只投影 Message 事件——
    /// 结束原因 / loop 边界在 roster 的状态列体现，不在此返回。无 DB 返回 None
    pub fn agent_log(&self, agent_id: &str, n: usize) -> Option<Vec<wem_protocol::message::Message>> {
        let db = self.session_manager.db()?;
        let conn = crate::repo::init::lock_db(&db);
        // 子 agent 的流入 session_events（session_id = agent_id），这里按 agent_id 读
        let events = crate::repo::session_repo::tail_events(&conn, agent_id, n);
        Some(events.into_iter().filter_map(|e| match e {
            SessionEvent::Message { message, .. } => Some(message),
            _ => None,
        }).collect())
    }

    // ─── Chat ─────────────────────────────────────────────────

    /// 启动一轮对话。事件不随返回值交给调用方——所有会话的 AgentEvent 经
    /// manager 的全局汇聚通道广播（subscribe_all_events），daemon 每连接
    /// 一个转发任务推给客户端，与发起连接解耦。
    pub async fn start_chat_stream(
        self: &Arc<Self>,
        id: &str,
        user_msg: String,
        request_id: Option<String>,
    ) -> Result<(), StartChatError> {
        // 惰性装载（resume 后首次发言直达；不存在返回 SessionNotFound）
        if !self.session_manager.load_session(id) {
            return Err(StartChatError::SessionNotFound);
        }
        let runtime = self.session_manager.get_runtime(id)
            .ok_or(StartChatError::SessionNotFound)?;

        let normalized_request_id = normalize_request_id(request_id);
        let mut idempotent_retry = false;

        {
            let mut rt = runtime.lock().await;
            if let Some(req_id) = normalized_request_id.as_deref() {
                if rt.is_request_processed(req_id) {
                    return Err(StartChatError::DuplicateRequestId);
                }
                if matches!(rt.state, AgentState::Running | AgentState::WaitingApproval) {
                    if rt.active_request_id() == Some(req_id) {
                        idempotent_retry = true;
                    } else {
                        return Err(StartChatError::SessionBusy);
                    }
                } else {
                    rt.set_state(AgentState::Running);
                    rt.begin_request(Some(req_id.to_string()));
                    // 新一轮：换全新取消令牌（CancellationToken 一次取消即永久，
                    // 不换则上一轮 abort 的旧令牌会让本轮 loop 一起步就退出）
                    rt.cancel = tokio_util::sync::CancellationToken::new();
                }
            } else {
                if matches!(rt.state, AgentState::Running | AgentState::WaitingApproval) {
                    return Err(StartChatError::SessionBusy);
                }
                rt.set_state(AgentState::Running);
                rt.begin_request(None);
                rt.cancel = tokio_util::sync::CancellationToken::new();
            }
        }

        if idempotent_retry {
            return Ok(()); // 事件经全局通道广播，重试方订阅即可收到
        }

        self.spawn_loop(id, &runtime, user_msg).await
    }

    /// 订阅全部会话的事件流（daemon 每连接转发任务用）
    pub fn subscribe_all_events(&self) -> broadcast::Receiver<(String, Option<String>, AgentEvent)> {
        self.session_manager.subscribe_all_events()
    }

    /// 订阅单个会话的事件流（per-session 通道直订；内存直连实现用）
    pub fn subscribe_session_events(&self, id: &str) -> Option<broadcast::Receiver<AgentEvent>> {
        self.session_manager.get_event_sender(id).map(|tx| tx.subscribe())
    }

    // ─── 控制 ────────────────────────────────────────────────

    /// 中止当前正在进行的轮次：取消的是 runtime 里「这一轮」的令牌，不是
    /// 会话本身——下一轮 start 会换新令牌，会话可继续用
    pub async fn abort_session(&self, id: &str) {
        if let Some(runtime) = self.session_manager.get_runtime(id) {
            runtime.lock().await.cancel.cancel();
        }
    }

    pub async fn resolve_permission(
        &self,
        id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ResolvePermissionError> {
        // 审批可能挂在主 agent，也可能挂在任一子 agent（Ask 决定写进各自
        // runtime 的 pending_approval）。取挂起者：先查主，没有再查子注册表
        let session = self.session_manager.get_session(id)
            .ok_or(ResolvePermissionError::SessionNotFound)?;

        // 主 agent 挂着 → 消费它
        let main_rt = session.runtime();
        let main_pending = main_rt.lock().await.pending_approval.take();
        let (pending, rt_arc) = match main_pending {
            Some(p) => (p, main_rt),
            // 主没有 → 遍历子 agent 找挂起者（注册表挂主 runtime）
            None => {
                let mut found = None;
                let sub_registry = session.runtime().lock().await.sub_agents.clone();
                for entry in sub_registry.iter() {
                    // 休眠的子 agent runtime 为 None，跳过
                    let Some(sub_rt) = entry.value().runtime.clone() else { continue };
                    let p = sub_rt.lock().await.pending_approval.take();
                    if let Some(p) = p {
                        found = Some((p, sub_rt));
                        break;
                    }
                }
                found.ok_or(ResolvePermissionError::NoPendingApproval)?
            }
        };
        {
            let mut rt = rt_arc.lock().await;
            if rt.state == AgentState::WaitingApproval {
                rt.set_state(AgentState::Running);
            }
        }
        pending.tx.send(decision)
            .map_err(|_| ResolvePermissionError::ApprovalChannelClosed)
    }

    pub async fn update_user_context(
        &self,
        id: &str,
        ctx: wem_protocol::session::UserContext,
    ) -> Result<(), UpdateContextError> {
        let runtime = self.session_manager.get_runtime(id)
            .ok_or(UpdateContextError::SessionNotFound)?;
        runtime.lock().await.user_context = ctx;
        Ok(())
    }

    // ─── 信息查询 ────────────────────────────────────────────

    pub fn list_models(&self) -> Vec<String> {
        self.registry.read().expect("registry lock poisoned").list_models()
    }

    pub fn stats(&self) -> crate::agent::stats::StatsSnapshot { self.stats.snapshot() }

    /// 会话权限规则快照（/permissions 命令用；deny 组在前、组内按来源优先级）
    pub async fn list_permissions(&self, id: &str) -> Result<Vec<wem_protocol::permission::PermissionRule>, String> {
        let runtime = self.session_manager.get_runtime(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        let permission = runtime.lock().await.permission.clone();
        let p = permission.lock().await;
        Ok(p.list_rules())
    }

    /// 手动触发压缩（/compact 命令用）。走与自动压缩同一条 compact 管线：
    /// 追加 boundary + LLM 摘要 + 刷新派生视图。
    ///
    /// 与 loop 互斥：自动压缩在 loop 的 loop 间隙执行，手动压缩必须避开进行中的
    /// loop——压缩把旧事件收进摘要，而 loop 的工具结果随后才落流，会产生孤儿
    /// tool_result（协议 400）。检查与占位在同一把 runtime 锁内完成（start_chat
    /// 的检查+置 Running 也在锁内），压缩期间新 loop 被 SessionBusy 拒绝。
    pub async fn force_compact(&self, id: &str) -> Result<(), String> {
        let runtime = self.session_manager.get_runtime(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        let cm = {
            let mut rt = runtime.lock().await;
            if matches!(rt.state, wem_protocol::event::AgentState::Running
                | wem_protocol::event::AgentState::WaitingApproval) {
                return Err("会话进行中，完成当前回复后再压缩".to_string());
            }
            // 占位（不发事件）：压缩期间 start_chat 因 Running 拒绝新 loop
            rt.set_state(wem_protocol::event::AgentState::Running);
            rt.context_manager.clone()
        };

        // 路由：policy.compact_model 优先（provider 成对换；对齐后台压缩的路由），
        // 未配置或查不到回退会话当前模型（空 → 默认；热重载后 read 到最新 registry）
        let session_model = runtime.lock().await.config.model.clone();
        let compact_model = cm.lock().await.policy().compact_model.clone();
        let route = {
            let registry = self.registry.read().expect("registry lock poisoned");
            match compact_model
                .filter(|m| registry.resolve(m).is_some())
            {
                Some(m) => registry.resolve_route(&m),
                None => registry.resolve_route(&session_model),
            }
        };
        let result = match route {
            Ok((model, provider)) => {
                let rm = self.session_manager.clone();
                let persist: PersistFn = Arc::new(move |id: &str, actor: &str, event: SessionEvent| {
                    rm.append_session_event(id, actor, event);
                });
                cm.lock().await.compact(id, crate::agent::session::MAIN_ACTOR, provider.as_ref(), &model, &persist).await
            }
            Err(e) => Err(e),
        };
        // 恢复空闲（成功失败都恢复——占位只为了压缩期间的互斥）
        runtime.lock().await.set_state(wem_protocol::event::AgentState::Idle);
        result
    }

    pub async fn set_session_model(&self, id: &str, model: String) -> Result<(), String> {
        let runtime = self.session_manager.get_runtime(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        self.registry.read().expect("registry lock poisoned").resolve_route(&model)?;
        runtime.lock().await.config.model = model;
        Ok(())
    }

    /// 会话级思考档位（运行时覆盖，语义同 set_session_model：不落事件流，
    /// daemon 重启后回到 agent_joined 快照值）。取值合法性在 RPC 层校验。
    pub async fn set_session_thinking(&self, id: &str, thinking: Option<String>) -> Result<(), String> {
        let runtime = self.session_manager.get_runtime(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        runtime.lock().await.config.thinking = thinking;
        Ok(())
    }

    // ─── 内部 ────────────────────────────────────────────────

    /// 消费后台任务完成通知：触发新 loop 让模型消化结果 + 广播 SystemNotice
    /// （客户端提示条）。通知只在 loop 成功启动时广播一次——先广播再启动的话，
    /// 会话忙时回队重试会每 500ms 重复广播同一条通知刷屏。会话不存在
    /// （已销毁）则丢弃。daemon 启动时 spawn 此循环。
    pub async fn watch_background_tasks(self: Arc<Self>) {
        let Some(mut rx) = self.tools.background_manager().take_receiver().await else {
            return;
        };
        while let Some(done) = rx.recv().await {
            // 完成通知走统一注入口：persist + 主 agent 上下文（source=System，
            // 修正此前经 start_chat_stream 错标成 User 的问题）+ 空闲时起新 loop。
            // 忙时 inject_and_start 只注入不打断（下个 step 边界看到）——
            // 原 SessionBusy 回队重试的路径不再需要。
            // 会话不存在：通知无处可去，丢弃
            if self.session_manager.get_session(&done.session_id).is_some() {
                if let Some(tx) = self.session_manager.get_event_sender(&done.session_id) {
                    let _ = tx.send(AgentEvent::SystemNotice { text: done.notice.clone() });
                }
                self.inject_and_start(&done.session_id, &done.notice, wem_protocol::session::MessageSource::System)
                    .await;
            }
        }
    }

    async fn spawn_loop(
        self: &Arc<Self>,
        session_id: &str,
        runtime: &Arc<Mutex<AgentRuntime>>,
        user_msg: String,
    ) -> Result<(), StartChatError> {
        let event_tx = self.session_manager.get_event_sender(session_id)
            .ok_or(StartChatError::SessionNotFound)?;
        // 取消令牌跟随「这一轮」：start_chat_stream 已换新令牌并写入 runtime。
        // 一次短锁取齐三样引用（clone Arc 后立即放锁——后续操作各持各的锁）
        let (cancel, permission, context_manager) = {
            let rt = runtime.lock().await;
            (rt.cancel.clone(), rt.permission.clone(), rt.context_manager.clone())
        };

        // 事件写入回调：SessionManager 的 append_event（唯一写入路径，内部处理物化）
        let rm = self.session_manager.clone();
        let persist_fn: PersistFn = Arc::new(move |id: &str, actor: &str, event: SessionEvent| {
            rm.append_session_event(id, actor, event);
        });

        let loop_runner = AgentLoop::new(
            session_id.to_string(),
            None, // 主 agent
            self.registry.clone(),
            self.tools.clone(),
            event_tx,
            cancel,
            persist_fn,
            context_manager,
            permission,
            self.hooks.clone(),
            self.stats.clone(),
            runtime.clone(),
            Some(self.control()),
        );

        tokio::spawn(async move {
            if let Err(e) = loop_runner.run(user_msg).await {
                tracing::error!("Agent loop error: {e}");
            }
        });

        Ok(())
    }
}

/// reload 结果摘要（RPC 应答 + config_info 更新的数据源）
#[derive(Debug, Clone, serde::Serialize)]
pub struct ReloadSummary {
    pub default_model: String,
    pub default_provider: String,
    pub provider_count: usize,
    pub max_tokens: u32,
}

// ─── 错误类型 ──────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum StartChatError {
    #[error("Session not found")]
    SessionNotFound,
    #[error("Session is already running")]
    SessionBusy,
    #[error("Duplicate request")]
    DuplicateRequestId,
}

#[derive(Debug, thiserror::Error)]
pub enum ResolvePermissionError {
    #[error("Session not found")]
    SessionNotFound,
    #[error("No pending approval")]
    NoPendingApproval,
    #[error("Approval channel closed")]
    ApprovalChannelClosed,
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateContextError {
    #[error("Session not found")]
    SessionNotFound,
}

fn normalize_request_id(request_id: Option<String>) -> Option<String> {
    request_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}
