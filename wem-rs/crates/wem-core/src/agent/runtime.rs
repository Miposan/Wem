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

use crate::agent::loop_runner::AgentLoop;
use crate::agent::model_registry::ModelRegistry;
use crate::agent::permission::{ApprovalDecision, PermissionMode};
use crate::agent::session::{AgentConfig, AgentRuntime, AgentEvent, Session, SessionManager, SessionState, SessionSummary};
use crate::agent::tools::ToolRegistry;
use crate::repo::Db;

/// 顶层编排器（daemon 持有一个实例）
pub struct AgentRuntimeHub {
    session_manager: Arc<SessionManager>,
    registry: ModelRegistry,
    tools: Arc<ToolRegistry>,
    max_context_tokens: u32,
    db: Option<Db>,
    hooks: crate::agent::hooks::HookEngine,
    stats: Arc<crate::agent::stats::AgentStats>,
}

impl AgentRuntimeHub {
    pub fn new(
        session_manager: Arc<SessionManager>,
        registry: ModelRegistry,
        tools: Arc<ToolRegistry>,
        max_context_tokens: u32,
        db: Option<Db>,
        hooks: crate::agent::hooks::HookEngine,
    ) -> Self {
        Self {
            session_manager,
            registry,
            tools,
            max_context_tokens,
            db,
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

    pub fn list_sessions(&self) -> Vec<String> {
        self.session_manager.list_sessions()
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

    pub fn subscribe_events(&self, id: &str) -> Option<broadcast::Receiver<AgentEvent>> {
        self.session_manager.get_event_sender(id).map(|tx| tx.subscribe())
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
        ctx: crate::agent::session::UserContext,
    ) -> Result<(), UpdateContextError> {
        let runtime = self.session_manager.get_runtime(id)
            .ok_or(UpdateContextError::SessionNotFound)?;
        runtime.lock().await.user_context = ctx;
        Ok(())
    }

    pub async fn permission_mode(&self, id: &str) -> Option<PermissionMode> {
        let runtime = self.session_manager.get_runtime(id)?;
        let permission = runtime.lock().await.permission.clone();
        Some(permission.lock().await.mode())
    }

    // ─── 信息查询 ────────────────────────────────────────────

    pub fn registry(&self) -> &ModelRegistry { &self.registry }
    pub fn list_models(&self) -> Vec<String> { self.registry.list_models() }

    pub fn resolve_model(&self, model: &str) -> Option<&crate::agent::model_registry::ModelEntry> {
        self.registry.resolve(model)
    }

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

    pub fn db(&self) -> Option<&Db> { self.db.as_ref() }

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

        let sm = self.session_manager.clone();
        let persist_fn: Arc<dyn Fn(&str, &[crate::agent::provider::Message]) + Send + Sync> =
            Arc::new(move |id: &str, msgs: &[crate::agent::provider::Message]| {
                sm.save_messages(id, msgs);
            });

        let loop_runner = AgentLoop::new(
            Arc::new(self.registry.clone()),
            self.tools.clone(),
            event_tx,
            cancel,
            max_ctx,
            persist_fn,
            permission,
            self.hooks.clone(),
            self.stats.clone(),
            runtime.clone(),
        );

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
