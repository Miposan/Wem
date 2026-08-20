//! AgentHub — daemon 顶层的 agent 执行中枢
//!
//! 编排器：管理房间（ChatRoom）生命周期、权限审批、事件订阅、AgentLoop 启动。
//! 不关心上层是 WS、HTTP 还是 CLI。
//!
//! 命名：AgentRuntime 管单房间的运行时状态；AgentHub 管 daemon 全局编排
//! （ChatRoomManager + 模型注册表 + 工具注册表 + hooks + 统计）。

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use tokio::sync::{broadcast, Mutex};

use wem_protocol::event::{AgentEvent, SessionState};
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::chat_room::AgentConfig;

use crate::agent::loop_runner::{AgentLoop, AgentLoopDeps, PersistFn};
use crate::agent::model_registry::ModelRegistry;
use crate::agent::chat_room::events::ChatRoomEvent;
use crate::agent::chat_room::{AgentRuntime, ChatRoom, ChatRoomManager};
use crate::agent::tools::ToolRegistry;

// 默认上下文窗口上限在 wem-protocol::context（窗口是模型属性，
// 房间不持有；每轮按「模型声明 > 默认」解析，见 loop_runner）

/// 顶层编排器（daemon 持有一个实例）
///
/// registry 与 hooks 是共享可替换状态（RwLock）：reload_config 原地换新，
/// AgentLoop 持同一 Arc，正在跑的 loop 下一轮 turn 即用新配置（当前轮不中断）。
pub struct AgentHub {
    chat_room_manager: Arc<ChatRoomManager>,
    registry: Arc<RwLock<ModelRegistry>>,
    tools: Arc<ToolRegistry>,
    hooks: Arc<RwLock<crate::agent::hooks::HookEngine>>,
    stats: Arc<crate::agent::stats::AgentStats>,
}

impl AgentHub {
    pub fn new(
        chat_room_manager: Arc<ChatRoomManager>,
        registry: ModelRegistry,
        tools: Arc<ToolRegistry>,
        hooks: crate::agent::hooks::HookEngine,
    ) -> Self {
        Self {
            chat_room_manager,
            registry: Arc::new(RwLock::new(registry)),
            tools,
            hooks: Arc::new(RwLock::new(hooks)),
            stats: Arc::new(crate::agent::stats::AgentStats::new()),
        }
    }

    /// 热重载 agent 配置：读配置 → 重建 providers/registry/hooks → 全部成功才提交。
    /// 两阶段提交：全局配置快照与 registry/hooks 同批替换——任一步失败全部保留旧态
    /// （避免「全局新配置 + 运行时旧状态」的分裂）。
    /// 生效语义：下一轮 turn（正在跑的 turn 不中断）。
    /// 不在热更范围（重启生效）：MCP 连接与工具集、server 绑定、数据库路径。
    pub fn reload_config(&self) -> Result<ReloadSummary, String> {
        let cfg = wem_protocol::config::read_config()?;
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
        wem_protocol::config::commit_config(cfg);
        *self.registry.write().expect("registry lock poisoned") = registry;
        *self.hooks.write().expect("hooks lock poisoned") = hooks;
        Ok(summary)
    }

    // ─── 房间管理 ─────────────────────────────────────────────

    pub fn create_chat_room(&self, mut config: AgentConfig) -> String {
        if config.allowed_tools.is_empty() {
            config.allowed_tools = self.tools.all_names();
        } else {
            let mut seen = HashSet::new();
            config.allowed_tools.retain(|name| seen.insert(name.clone()));
        }
        self.chat_room_manager.create_chat_room(config)
    }

    /// 惰性装载房间（resume：不在内存则从事件流派生）
    pub fn load_chat_room(&self, id: &str) -> bool {
        self.chat_room_manager.load_chat_room(id).is_some()
    }

    pub fn list_chat_room_summaries(&self, workspace: Option<&str>) -> Vec<wem_protocol::chat_room::ChatRoomSummary> {
        self.chat_room_manager.list_chat_room_summaries(workspace)
    }

    /// 项目聚合列表（projects.list：distinct workspace 按最近活跃倒序）
    pub fn list_projects(&self) -> Vec<wem_protocol::project::ProjectSummary> {
        self.chat_room_manager.list_projects()
    }

    pub fn destroy_chat_room(&self, id: &str) -> bool {
        self.chat_room_manager.destroy_chat_room(id)
    }

    pub fn get_chat_room(&self, id: &str) -> Option<Arc<Mutex<ChatRoom>>> {
        self.chat_room_manager.get_chat_room(id)
    }

    pub fn get_runtime(&self, id: &str) -> Option<Arc<Mutex<AgentRuntime>>> {
        self.chat_room_manager.get_runtime(id)
    }

    /// 是否有房间正在干活（turn 进行中或等待审批）。daemon 退休监控用。
    pub fn has_active_work(&self) -> bool {
        self.chat_room_manager.has_active_work()
    }

    // ─── Chat ─────────────────────────────────────────────────

    /// 启动一轮对话。事件不随返回值交给调用方——所有房间的 AgentEvent 经
    /// manager 的全局汇聚通道广播（subscribe_all_events），daemon 每连接
    /// 一个转发任务推给客户端，与发起连接解耦。
    pub async fn start_chat_stream(
        &self,
        id: &str,
        user_msg: String,
        request_id: Option<String>,
    ) -> Result<(), StartChatError> {
        // 惰性装载（resume 后首次发言直达；不存在返回 ChatRoomNotFound）
        let room = self
            .chat_room_manager
            .load_chat_room(id)
            .ok_or(StartChatError::ChatRoomNotFound)?;
        let runtime = self.chat_room_manager.get_runtime(id)
            .ok_or(StartChatError::ChatRoomNotFound)?;

        let normalized_request_id = normalize_request_id(request_id);
        let mut idempotent_retry = false;

        {
            let mut rt = runtime.lock().await;
            if let Some(req_id) = normalized_request_id.as_deref() {
                if rt.is_request_processed(req_id) {
                    return Err(StartChatError::DuplicateRequestId);
                }
                if matches!(rt.state, SessionState::Running | SessionState::WaitingApproval) {
                    if rt.active_request_id() == Some(req_id) {
                        idempotent_retry = true;
                    } else {
                        return Err(StartChatError::ChatRoomBusy);
                    }
                } else {
                    rt.set_state(SessionState::Running);
                    rt.begin_request(Some(req_id.to_string()));
                    // 新一轮：换全新取消令牌（CancellationToken 一次取消即永久，
                    // 不换则上一轮 abort 的旧令牌会让本轮 loop 一起步就退出）
                    rt.cancel = tokio_util::sync::CancellationToken::new();
                }
            } else {
                if matches!(rt.state, SessionState::Running | SessionState::WaitingApproval) {
                    return Err(StartChatError::ChatRoomBusy);
                }
                rt.set_state(SessionState::Running);
                rt.begin_request(None);
                rt.cancel = tokio_util::sync::CancellationToken::new();
            }
        }

        if idempotent_retry {
            return Ok(()); // 事件经全局通道广播，重试方订阅即可收到
        }

        self.spawn_loop(id, &room, &runtime, user_msg).await
            .map_err(|_| StartChatError::ChatRoomBusy)
    }

    /// 订阅全部房间的事件流（daemon 每连接转发任务用）
    pub fn subscribe_all_events(&self) -> broadcast::Receiver<(String, AgentEvent)> {
        self.chat_room_manager.subscribe_all_events()
    }

    /// 订阅单个房间的事件流（per-room 通道直订；内存直连实现用）
    pub fn subscribe_room_events(&self, id: &str) -> Option<broadcast::Receiver<AgentEvent>> {
        self.chat_room_manager.get_event_sender(id).map(|tx| tx.subscribe())
    }

    // ─── 控制 ────────────────────────────────────────────────

    /// 中止当前正在进行的轮次：取消的是 runtime 里「这一轮」的令牌，不是
    /// 房间本身——下一轮 start 会换新令牌，房间可继续用
    pub async fn abort_chat_room(&self, id: &str) {
        if let Some(runtime) = self.chat_room_manager.get_runtime(id) {
            runtime.lock().await.cancel.cancel();
        }
    }

    pub async fn resolve_permission(
        &self,
        id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ResolvePermissionError> {
        let runtime = self.chat_room_manager.get_runtime(id)
            .ok_or(ResolvePermissionError::ChatRoomNotFound)?;

        let pending = {
            let mut rt = runtime.lock().await;
            let pending = rt.pending_approval.take()
                .ok_or(ResolvePermissionError::NoPendingApproval)?;
            if rt.state == SessionState::WaitingApproval {
                rt.set_state(SessionState::Running);
            }
            pending
        };

        pending.tx.send(decision)
            .map_err(|_| ResolvePermissionError::ApprovalChannelClosed)
    }

    pub async fn update_user_context(
        &self,
        id: &str,
        ctx: wem_protocol::chat_room::UserContext,
    ) -> Result<(), UpdateContextError> {
        let runtime = self.chat_room_manager.get_runtime(id)
            .ok_or(UpdateContextError::ChatRoomNotFound)?;
        runtime.lock().await.user_context = ctx;
        Ok(())
    }

    // ─── 信息查询 ────────────────────────────────────────────

    pub fn list_models(&self) -> Vec<String> {
        self.registry.read().expect("registry lock poisoned").list_models()
    }

    pub fn stats(&self) -> crate::agent::stats::StatsSnapshot { self.stats.snapshot() }

    /// 房间权限规则快照（/permissions 命令用；deny 组在前、组内按来源优先级）
    pub async fn list_permissions(&self, id: &str) -> Result<Vec<wem_protocol::permission::PermissionRule>, String> {
        let runtime = self.chat_room_manager.get_runtime(id)
            .ok_or_else(|| "房间不存在".to_string())?;
        let permission = runtime.lock().await.permission.clone();
        let p = permission.lock().await;
        Ok(p.list_rules())
    }

    /// 手动触发压缩（/compact 命令用）。走与自动压缩同一条 compact 管线：
    /// 追加 boundary + LLM 摘要 + 刷新派生视图。
    ///
    /// 与 turn 互斥：自动压缩在 loop 的 turn 间隙执行，手动压缩必须避开进行中的
    /// turn——压缩把旧事件收进摘要，而 turn 的工具结果随后才落流，会产生孤儿
    /// tool_result（协议 400）。检查与占位在同一把 runtime 锁内完成（start_chat
    /// 的检查+置 Running 也在锁内），压缩期间新 turn 被 ChatRoomBusy 拒绝。
    pub async fn force_compact(&self, id: &str) -> Result<(), String> {
        let room = self.chat_room_manager.get_chat_room(id)
            .ok_or_else(|| "房间不存在".to_string())?;
        let cm = self.chat_room_manager.get_context_manager(id)
            .ok_or_else(|| "房间不存在".to_string())?;
        let runtime = self.chat_room_manager.get_runtime(id)
            .ok_or_else(|| "房间不存在".to_string())?;
        {
            let mut rt = runtime.lock().await;
            if matches!(rt.state, wem_protocol::event::SessionState::Running
                | wem_protocol::event::SessionState::WaitingApproval) {
                return Err("会话进行中，完成当前回复后再压缩".to_string());
            }
            // 占位（不发事件）：压缩期间 start_chat 因 Running 拒绝新 turn
            rt.set_state(wem_protocol::event::SessionState::Running);
        }

        // 路由（空 → 默认模型；热重载后 read 到最新 registry）
        let model = runtime.lock().await.config.model.clone();
        let route = {
            let registry = self.registry.read().expect("registry lock poisoned");
            registry.resolve_route(&model)
        };
        let result = match route {
            Ok((model, provider)) => {
                let rm = self.chat_room_manager.clone();
                let persist: PersistFn = Arc::new(move |id: &str, actor: &str, event: ChatRoomEvent| {
                    rm.append_chat_room_event(id, actor, event);
                });
                cm.lock().await.compact(&room, id, crate::agent::chat_room::MAIN_ACTOR, provider.as_ref(), &model, &persist).await;
                Ok(())
            }
            Err(e) => Err(e),
        };
        // 恢复空闲（成功失败都恢复——占位只为了压缩期间的互斥）
        runtime.lock().await.set_state(wem_protocol::event::SessionState::Idle);
        result
    }

    pub async fn set_chat_room_model(&self, id: &str, model: String) -> Result<(), String> {
        let runtime = self.chat_room_manager.get_runtime(id)
            .ok_or_else(|| "房间不存在".to_string())?;
        self.registry.read().expect("registry lock poisoned").resolve_route(&model)?;
        runtime.lock().await.config.model = model;
        Ok(())
    }

    // ─── 内部 ────────────────────────────────────────────────

    /// 消费后台任务完成通知：触发新 turn 让模型消化结果 + 广播 SystemNotice
    /// （客户端提示条）。通知只在 turn 成功启动时广播一次——先广播再启动的话，
    /// 房间忙时回队重试会每 500ms 重复广播同一条通知刷屏。房间不存在
    /// （已销毁）则丢弃。daemon 启动时 spawn 此循环。
    pub async fn watch_background_tasks(self: Arc<Self>) {
        let Some(mut rx) = self.tools.background_manager().take_receiver().await else {
            return;
        };
        while let Some(done) = rx.recv().await {
            match self.start_chat_stream(&done.room_id, done.notice.clone(), None).await {
                Ok(_) => {
                    if let Some(tx) = self.chat_room_manager.get_event_sender(&done.room_id) {
                        let _ = tx.send(AgentEvent::SystemNotice { text: done.notice });
                    }
                }
                Err(StartChatError::ChatRoomBusy) => {
                    // 忙：回队尾 + 小延迟防自旋（下一次循环重试）
                    let tx = self.tools.background_manager().resend_channel();
                    let _ = tx.send(done).await;
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
                Err(_) => {} // 房间不存在：通知无处可去，丢弃
            }
        }
    }

    async fn spawn_loop(
        &self,
        chat_room_id: &str,
        room: &Arc<Mutex<ChatRoom>>,
        runtime: &Arc<Mutex<AgentRuntime>>,
        user_msg: String,
    ) -> Result<(), ChatError> {
        let event_tx = self.chat_room_manager.get_event_sender(chat_room_id)
            .ok_or(ChatError::Internal)?;
        // 取消令牌跟随「这一轮」：start_chat_stream 已换新令牌并写入 runtime
        let cancel = runtime.lock().await.cancel.clone();

        let permission = runtime.lock().await.permission.clone();
        let context_manager = self.chat_room_manager
            .get_context_manager(chat_room_id)
            .ok_or(ChatError::Internal)?;

        // 事件写入回调：ChatRoomManager 的 append_event（唯一写入路径，内部处理物化）
        let rm = self.chat_room_manager.clone();
        let persist_fn: PersistFn = Arc::new(move |id: &str, actor: &str, event: ChatRoomEvent| {
            rm.append_chat_room_event(id, actor, event);
        });

        let loop_runner = AgentLoop::new(AgentLoopDeps {
            registry: self.registry.clone(),
            tools: self.tools.clone(),
            event_tx,
            cancel,
            persist_fn,
            context_manager,
            permission,
            hooks: self.hooks.clone(),
            stats: self.stats.clone(),
            runtime: runtime.clone(),
        });

        let room = room.clone();
        tokio::spawn(async move {
            if let Err(e) = loop_runner.run(&room, user_msg).await {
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
pub enum ChatError {
    #[error("Internal error")]
    Internal,
}

#[derive(Debug, thiserror::Error)]
pub enum StartChatError {
    #[error("Room not found")]
    ChatRoomNotFound,
    #[error("Room is already running")]
    ChatRoomBusy,
    #[error("Duplicate request")]
    DuplicateRequestId,
}

#[derive(Debug, thiserror::Error)]
pub enum ResolvePermissionError {
    #[error("Room not found")]
    ChatRoomNotFound,
    #[error("No pending approval")]
    NoPendingApproval,
    #[error("Approval channel closed")]
    ApprovalChannelClosed,
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateContextError {
    #[error("Room not found")]
    ChatRoomNotFound,
}

fn normalize_request_id(request_id: Option<String>) -> Option<String> {
    request_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}
