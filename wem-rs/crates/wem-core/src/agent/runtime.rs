//! AgentRuntime — 传输层无关的运行时内核
//!
//! 编排器：管理 session 生命周期、权限审批、事件订阅、AgentLoop 启动。
//! 不关心上层是 WS、HTTP 还是 CLI。
//!
//! 三层分离：
//! - Session（纯对话历史）— 从 SessionManager 按需加载
//! - AgentConfig（agent 能力）— 在 AgentRuntime 上
//! - AgentRuntime（运行时状态）— 在 SessionManager 的 ActiveAgent 里

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::{broadcast, Mutex};

use crate::agent::model_registry::ModelRegistry;
use wem_protocol::event::{AgentEvent, SessionState};
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::{AgentConfig, SessionSummary};

use crate::agent::loop_runner::{AgentLoop, AgentLoopDeps, PersistFn};
use crate::agent::session::{AgentRuntime, Session, SessionManager};
use crate::agent::tools::ToolRegistry;

/// 默认上下文窗口上限（会话未显式配置 max_context_tokens 时使用）。
/// 单一信息源：daemon 初始化 + 客户端测试共用此常量。
pub const DEFAULT_MAX_CONTEXT_TOKENS: u32 = 200_000;

/// 顶层编排器（daemon 持有一个实例）
pub struct AgentRuntimeHub {
    session_manager: Arc<SessionManager>,
    registry: ModelRegistry,
    tools: Arc<ToolRegistry>,
    max_context_tokens: u32,
    hooks: crate::agent::hooks::HookEngine,
    stats: Arc<crate::agent::stats::AgentStats>,
}

impl AgentRuntimeHub {
    pub fn new(
        session_manager: Arc<SessionManager>,
        registry: ModelRegistry,
        tools: Arc<ToolRegistry>,
        max_context_tokens: u32,
        hooks: crate::agent::hooks::HookEngine,
    ) -> Self {
        Self {
            session_manager,
            registry,
            tools,
            max_context_tokens,
            hooks,
            stats: Arc::new(crate::agent::stats::AgentStats::new()),
        }
    }

    // ─── Session 管理 ─────────────────────────────────────────

    pub fn create_session(&self, mut config: AgentConfig) -> String {
        if config.allowed_tools.is_empty() {
            config.allowed_tools = self.tools.all_names();
        } else {
            let mut seen = HashSet::new();
            config.allowed_tools.retain(|name| seen.insert(name.clone()));
        }
        self.session_manager.create_session(config)
    }

    pub fn list_session_summaries(&self, workspace: Option<&str>) -> Vec<SessionSummary> {
        self.session_manager.list_session_summaries(workspace)
    }

    pub fn destroy_session(&self, id: &str) -> bool {
        self.session_manager.destroy_session(id)
    }

    pub fn get_session(&self, id: &str) -> Option<Arc<Mutex<Session>>> {
        self.session_manager.get_session(id)
    }

    pub fn get_runtime(&self, id: &str) -> Option<Arc<Mutex<AgentRuntime>>> {
        self.session_manager.get_runtime(id)
    }

    // ─── Chat ─────────────────────────────────────────────────

    pub async fn start_chat_stream(
        &self,
        id: &str,
        user_msg: String,
        request_id: Option<String>,
    ) -> Result<broadcast::Receiver<AgentEvent>, StartChatError> {
        let session = self.session_manager.get_session(id)
            .ok_or(StartChatError::SessionNotFound)?;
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
                if matches!(rt.state, SessionState::Running | SessionState::WaitingApproval) {
                    if rt.active_request_id() == Some(req_id) {
                        idempotent_retry = true;
                    } else {
                        return Err(StartChatError::SessionBusy);
                    }
                } else {
                    rt.set_state(SessionState::Running);
                    rt.begin_request(Some(req_id.to_string()));
                }
            } else {
                if matches!(rt.state, SessionState::Running | SessionState::WaitingApproval) {
                    return Err(StartChatError::SessionBusy);
                }
                rt.set_state(SessionState::Running);
                rt.begin_request(None);
            }
        }

        if idempotent_retry {
            let tx = self.session_manager.get_event_sender(id)
                .ok_or(StartChatError::SessionNotFound)?;
            return Ok(tx.subscribe());
        }

        self.spawn_loop(id, &session, &runtime, user_msg).await
            .map_err(|_| StartChatError::SessionBusy)
    }

    // ─── 控制 ────────────────────────────────────────────────

    pub fn abort_session(&self, id: &str) {
        if let Some(cancel) = self.session_manager.get_cancel_token(id) {
            cancel.cancel();
        }
    }

    pub async fn resolve_permission(
        &self,
        id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ResolvePermissionError> {
        let runtime = self.session_manager.get_runtime(id)
            .ok_or(ResolvePermissionError::SessionNotFound)?;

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
        ctx: wem_protocol::session::UserContext,
    ) -> Result<(), UpdateContextError> {
        let runtime = self.session_manager.get_runtime(id)
            .ok_or(UpdateContextError::SessionNotFound)?;
        runtime.lock().await.user_context = ctx;
        Ok(())
    }

    // ─── 信息查询 ────────────────────────────────────────────

    pub fn list_models(&self) -> Vec<String> { self.registry.list_models() }

    pub fn stats(&self) -> crate::agent::stats::StatsSnapshot { self.stats.snapshot() }

    pub async fn set_session_model(&self, id: &str, model: String) -> Result<(), String> {
        let runtime = self.session_manager.get_runtime(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        if self.registry.resolve(&model).is_none() {
            return Err(format!("模型 '{model}' 未注册（无对应 provider 端点）"));
        }
        runtime.lock().await.config.model = model;
        Ok(())
    }

    // ─── 内部 ────────────────────────────────────────────────

    async fn spawn_loop(
        &self,
        _session_id: &str,
        session: &Arc<Mutex<Session>>,
        runtime: &Arc<Mutex<AgentRuntime>>,
        user_msg: String,
    ) -> Result<broadcast::Receiver<AgentEvent>, ChatError> {
        let event_tx = self.session_manager.get_event_sender(_session_id)
            .ok_or(ChatError::Internal)?;
        let cancel = self.session_manager.get_cancel_token(_session_id)
            .ok_or(ChatError::Internal)?;
        let rx = event_tx.subscribe();

        let (max_ctx, permission) = {
            let rt = runtime.lock().await;
            let max_ctx = rt.config.max_context_tokens.unwrap_or(self.max_context_tokens);
            (max_ctx, rt.permission.clone())
        };

        // 持久化回调：闭包捕获 SessionManager，把消息快照落库
        let sm = self.session_manager.clone();
        let persist_fn: PersistFn = Arc::new(move |id: &str, msgs: &[crate::agent::provider::Message]| {
            sm.save_messages(id, msgs);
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

        let session = session.clone();
        tokio::spawn(async move {
            if let Err(e) = loop_runner.run(&session, user_msg).await {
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
