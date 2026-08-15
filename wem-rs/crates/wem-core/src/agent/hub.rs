//! AgentHub — daemon 顶层的 agent 执行中枢
//!
//! 编排器：管理房间（ChatRoom）生命周期、权限审批、事件订阅、AgentLoop 启动。
//! 不关心上层是 WS、HTTP 还是 CLI。
//!
//! 命名：AgentRuntime 管单房间的运行时状态；AgentHub 管 daemon 全局编排
//! （ChatRoomManager + 模型注册表 + 工具注册表 + hooks + 统计）。

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::{broadcast, Mutex};

use wem_protocol::event::{AgentEvent, SessionState};
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::room::AgentConfig;

use crate::agent::loop_runner::{AgentLoop, AgentLoopDeps, PersistFn};
use crate::agent::model_registry::ModelRegistry;
use crate::agent::chat_room::events::ChatRoomEvent;
use crate::agent::chat_room::{AgentRuntime, ChatRoom, ChatRoomManager};
use crate::agent::tools::ToolRegistry;

/// 默认上下文窗口上限（房间未显式配置 max_context_tokens 时使用）。
/// 单一信息源：daemon 初始化 + 客户端测试共用此常量。
pub const DEFAULT_MAX_CONTEXT_TOKENS: u32 = 200_000;

/// 顶层编排器（daemon 持有一个实例）
pub struct AgentHub {
    chat_room_manager: Arc<ChatRoomManager>,
    registry: ModelRegistry,
    tools: Arc<ToolRegistry>,
    max_context_tokens: u32,
    hooks: crate::agent::hooks::HookEngine,
    stats: Arc<crate::agent::stats::AgentStats>,
}

impl AgentHub {
    pub fn new(
        chat_room_manager: Arc<ChatRoomManager>,
        registry: ModelRegistry,
        tools: Arc<ToolRegistry>,
        max_context_tokens: u32,
        hooks: crate::agent::hooks::HookEngine,
    ) -> Self {
        Self {
            chat_room_manager,
            registry,
            tools,
            max_context_tokens,
            hooks,
            stats: Arc::new(crate::agent::stats::AgentStats::new()),
        }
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

    pub fn list_chat_room_summaries(&self, workspace: Option<&str>) -> Vec<wem_protocol::room::ChatRoomSummary> {
        self.chat_room_manager.list_chat_room_summaries(workspace)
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

    // ─── Chat ─────────────────────────────────────────────────

    pub async fn start_chat_stream(
        &self,
        id: &str,
        user_msg: String,
        request_id: Option<String>,
    ) -> Result<broadcast::Receiver<AgentEvent>, StartChatError> {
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
                }
            } else {
                if matches!(rt.state, SessionState::Running | SessionState::WaitingApproval) {
                    return Err(StartChatError::ChatRoomBusy);
                }
                rt.set_state(SessionState::Running);
                rt.begin_request(None);
            }
        }

        if idempotent_retry {
            let tx = self.chat_room_manager.get_event_sender(id)
                .ok_or(StartChatError::ChatRoomNotFound)?;
            return Ok(tx.subscribe());
        }

        self.spawn_loop(id, &room, &runtime, user_msg).await
            .map_err(|_| StartChatError::ChatRoomBusy)
    }

    // ─── 控制 ────────────────────────────────────────────────

    pub fn abort_chat_room(&self, id: &str) {
        if let Some(cancel) = self.chat_room_manager.get_cancel_token(id) {
            cancel.cancel();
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
        ctx: wem_protocol::room::UserContext,
    ) -> Result<(), UpdateContextError> {
        let runtime = self.chat_room_manager.get_runtime(id)
            .ok_or(UpdateContextError::ChatRoomNotFound)?;
        runtime.lock().await.user_context = ctx;
        Ok(())
    }

    // ─── 信息查询 ────────────────────────────────────────────

    pub fn list_models(&self) -> Vec<String> { self.registry.list_models() }

    pub fn stats(&self) -> crate::agent::stats::StatsSnapshot { self.stats.snapshot() }

    pub async fn set_chat_room_model(&self, id: &str, model: String) -> Result<(), String> {
        let runtime = self.chat_room_manager.get_runtime(id)
            .ok_or_else(|| "房间不存在".to_string())?;
        if self.registry.resolve(&model).is_none() {
            return Err(format!("模型 '{model}' 未注册（无对应 provider 端点）"));
        }
        runtime.lock().await.config.model = model;
        Ok(())
    }

    // ─── 内部 ────────────────────────────────────────────────

    async fn spawn_loop(
        &self,
        chat_room_id: &str,
        room: &Arc<Mutex<ChatRoom>>,
        runtime: &Arc<Mutex<AgentRuntime>>,
        user_msg: String,
    ) -> Result<broadcast::Receiver<AgentEvent>, ChatError> {
        let event_tx = self.chat_room_manager.get_event_sender(chat_room_id)
            .ok_or(ChatError::Internal)?;
        let cancel = self.chat_room_manager.get_cancel_token(chat_room_id)
            .ok_or(ChatError::Internal)?;
        let rx = event_tx.subscribe();

        let (max_ctx, permission) = {
            let rt = runtime.lock().await;
            let max_ctx = rt.config.max_context_tokens.unwrap_or(self.max_context_tokens);
            (max_ctx, rt.permission.clone())
        };

        // 事件写入回调：ChatRoomManager 的 append_event（唯一写入路径，内部处理物化）
        let rm = self.chat_room_manager.clone();
        let persist_fn: PersistFn = Arc::new(move |id: &str, actor: &str, event: ChatRoomEvent| {
            rm.append_chat_room_event(id, actor, event);
        });

        let loop_runner = AgentLoop::new(AgentLoopDeps {
            registry: Arc::new(self.registry.clone()),
            tools: self.tools.clone(),
            event_tx,
            cancel,
            max_context_tokens: max_ctx,
            persist_fn,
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

        Ok(rx)
    }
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
