//! Agent Runtime — 传输层无关的运行时内核
//!
//! 简单 session 模型：创建 session → 发消息 → 接收事件。
//! Workspace 记忆通过 prompt 注入，与 session 无关。

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::broadcast;

use crate::agent::loop_runner::AgentLoop;
use crate::agent::model_registry::ModelRegistry;
use crate::agent::session::{AgentEvent, SessionConfig, SessionManager, SessionState};
use crate::agent::tools::ToolRegistry;
use crate::repo::Db;

pub struct AgentRuntime {
    session_manager: Arc<SessionManager>,
    registry: ModelRegistry,
    tools: Arc<ToolRegistry>,
    max_context_tokens: u32,
    db: Option<Db>,
}

impl AgentRuntime {
    pub fn new(
        session_manager: Arc<SessionManager>,
        registry: ModelRegistry,
        tools: Arc<ToolRegistry>,
        max_context_tokens: u32,
        db: Option<Db>,
    ) -> Self {
        Self {
            session_manager,
            registry,
            tools,
            max_context_tokens,
            db,
        }
    }

    // ─── Session 管理 ─────────────────────────────────────────

    pub fn create_session(&self, mut config: SessionConfig) -> String {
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

    pub fn destroy_session(&self, id: &str) -> bool {
        self.session_manager.destroy_session(id)
    }

    // ─── Chat ─────────────────────────────────────────────────

    pub async fn start_chat_stream(
        &self,
        id: &str,
        user_msg: String,
        request_id: Option<String>,
    ) -> Result<broadcast::Receiver<AgentEvent>, StartChatError> {
        let session = self
            .session_manager
            .get_session(id)
            .ok_or(StartChatError::SessionNotFound)?;

        let normalized_request_id = normalize_request_id(request_id);
        let mut idempotent_retry = false;

        {
            let mut s = session.lock().await;
            if let Some(req_id) = normalized_request_id.as_deref() {
                if s.is_request_processed(req_id) {
                    return Err(StartChatError::DuplicateRequestId);
                }
                if matches!(s.state, SessionState::Running | SessionState::WaitingApproval) {
                    if s.active_request_id() == Some(req_id) {
                        idempotent_retry = true;
                    } else {
                        return Err(StartChatError::SessionBusy);
                    }
                } else {
                    s.set_state(SessionState::Running);
                    s.begin_request(Some(req_id.to_string()));
                }
            } else {
                if matches!(s.state, SessionState::Running | SessionState::WaitingApproval) {
                    return Err(StartChatError::SessionBusy);
                }
                s.set_state(SessionState::Running);
                s.begin_request(None);
            }
        }

        if idempotent_retry {
            let rx = self.session_manager.get_event_sender(id)
                .ok_or(StartChatError::SessionNotFound)?;
            return Ok(rx.subscribe());
        }

        self.spawn_loop(id, &session, user_msg).await
            .map_err(|_| StartChatError::SessionBusy)
    }

    // ─── 控制方法 ────────────────────────────────────────────────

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
        approved: bool,
    ) -> Result<(), ResolvePermissionError> {
        let session = self
            .session_manager
            .get_session(id)
            .ok_or(ResolvePermissionError::SessionNotFound)?;

        let pending = {
            let mut s = session.lock().await;
            let pending = s
                .pending_approval
                .take()
                .ok_or(ResolvePermissionError::NoPendingApproval)?;
            if s.state == SessionState::WaitingApproval {
                s.set_state(SessionState::Running);
            }
            pending
        };

        pending
            .tx
            .send(approved)
            .map_err(|_| ResolvePermissionError::ApprovalChannelClosed)
    }

    pub async fn update_user_context(
        &self,
        id: &str,
        ctx: crate::agent::session::UserContext,
    ) -> Result<(), UpdateContextError> {
        let session = self
            .session_manager
            .get_session(id)
            .ok_or(UpdateContextError::SessionNotFound)?;
        let mut s = session.lock().await;
        s.user_context = ctx;
        Ok(())
    }

    // ─── 信息查询 ────────────────────────────────────────────────

    pub fn registry(&self) -> &ModelRegistry {
        &self.registry
    }

    pub fn db(&self) -> Option<&Db> {
        self.db.as_ref()
    }

    pub fn todo_store(&self) -> crate::agent::tools::todo_ops::TodoStore {
        self.tools.todo_store()
    }

    pub fn load_todos(&self, session_id: &str) {
        if let Some(db) = &self.db {
            let items = crate::agent::tools::todo_ops::load_from_db(db, session_id);
            let store = self.tools.todo_store();
            let mut s = store.lock().unwrap();
            if !items.is_empty() {
                s.insert(session_id.to_string(), items);
            }
        }
    }

    // ─── 内部方法 ────────────────────────────────────────────────

    async fn spawn_loop(
        &self,
        session_id: &str,
        session: &Arc<tokio::sync::Mutex<crate::agent::session::Session>>,
        user_msg: String,
    ) -> Result<broadcast::Receiver<AgentEvent>, ChatError> {
        let event_tx = self
            .session_manager
            .get_event_sender(session_id)
            .ok_or(ChatError::Internal)?;
        let rx = event_tx.subscribe();

        let cancel = self
            .session_manager
            .get_cancel_token(session_id)
            .ok_or(ChatError::Internal)?;

        let max_ctx = {
            let s = session.lock().await;
            s.config.max_context_tokens.unwrap_or(self.max_context_tokens)
        };

        let (provider, _) = self.registry.get();

        let sm = self.session_manager.clone();
        let persist_fn: Arc<dyn Fn(&str, &[crate::agent::provider::Message]) + Send + Sync> =
            Arc::new(move |id: &str, msgs: &[crate::agent::provider::Message]| {
                sm.save_messages(id, msgs);
            });

        let loop_runner = AgentLoop::new(
            provider.clone(),
            self.tools.clone(),
            event_tx,
            cancel,
            max_ctx,
            self.db.clone(),
            persist_fn,
        );

        let session = session.clone();
        tokio::spawn(async move {
            if let Err(e) = loop_runner.run(&session, user_msg).await {
                tracing::error!("Agent loop error: {}", e);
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
