//! Agent Runtime — 传输层无关的运行时内核
//!
//! 提供两种对话模式：
//! - **Free 模式** (`chat_free`)：全局唯一，Router 分类，消息临时，记忆持久
//! - **Focus 模式** (`chat_focus`)：绑定 task，session_id = task_id，消息持久

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::broadcast;

use crate::agent::loop_runner::AgentLoop;
use crate::agent::model_registry::{ModelRegistry, ModelRole};
use crate::agent::provider::Message;
use crate::agent::router::{RouteDecision, Router};
use crate::agent::session::{AgentEvent, SessionConfig, SessionManager, SessionState};
use crate::agent::task_context::{ContextLoader, TaskContext};
use crate::agent::tools::ToolRegistry;
use crate::repo::Db;

pub struct AgentRuntime {
    session_manager: Arc<SessionManager>,
    registry: ModelRegistry,
    tools: Arc<ToolRegistry>,
    max_context_tokens: u32,
    db: Option<Db>,
    free_session_id: std::sync::RwLock<Option<String>>,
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
            free_session_id: std::sync::RwLock::new(None),
        }
    }

    // ─── Free 模式 ─────────────────────────────────────────

    /// Free 模式对话入口
    ///
    /// - 全局唯一：同一时刻只有一个 Free 模式对话
    /// - Router 分类：每条消息都经过 Router 决策
    /// - 消息临时：每次对话前清空上轮消息
    /// - 记忆持久：Agent 通过工具写入 /wem/memory/
    pub async fn chat_free(
        &self,
        user_msg: String,
    ) -> Result<broadcast::Receiver<AgentEvent>, ChatError> {
        let session_id = self.ensure_free_session();
        let session = self
            .session_manager
            .get_session(&session_id)
            .ok_or(ChatError::Internal)?;

        // 状态检查 + 清空上轮消息
        {
            let mut s = session.lock().await;
            match s.state {
                SessionState::Running | SessionState::WaitingApproval => {
                    return Err(ChatError::Busy);
                }
                _ => {
                    s.messages.clear();
                    s.finish_request();
                    s.set_state(SessionState::Running);
                }
            }
        }

        // Router 分类
        let decision = self.classify_route(&user_msg).await;
        tracing::info!("Free mode route: {:?}", decision);

        // 路由驱动的 task 状态切换 + 上下文加载
        let task_ctx = self.apply_route_decision(&decision);

        // 注入 task 上下文
        {
            let mut s = session.lock().await;
            s.config.system_prompt_override = task_ctx.map(|ctx| ctx.to_prompt_section());
        }

        // 启动 loop（不持久化）
        self.spawn_loop(&session_id, &session, user_msg, false).await
    }

    /// 获取 Free 模式的 session ID（首次调用会创建 session）
    pub fn ensure_free_session_id(&self) -> String {
        self.ensure_free_session()
    }

    // ─── Focus 模式 ─────────────────────────────────────────

    /// Focus 模式对话入口
    ///
    /// - 绑定 task：session_id = task_id
    /// - 消息持久化：跨 turn 保留，支持上下文压缩
    /// - 无 Router：直接加载 task 上下文
    pub async fn chat_focus(
        &self,
        task_id: &str,
        user_msg: String,
    ) -> Result<broadcast::Receiver<AgentEvent>, ChatError> {
        let task_ctx = self.load_task_context(task_id)
            .ok_or(ChatError::TaskNotFound)?;

        let session_id = self.ensure_focus_session(task_id, &task_ctx);

        let session = self
            .session_manager
            .get_session(&session_id)
            .ok_or(ChatError::Internal)?;

        // 状态检查 + 注入上下文
        {
            let mut s = session.lock().await;
            match s.state {
                SessionState::Running | SessionState::WaitingApproval => {
                    return Err(ChatError::Busy);
                }
                _ => {
                    s.config.system_prompt_override = Some(task_ctx.to_prompt_section());
                    s.set_state(SessionState::Running);
                }
            }
        }

        // 启动 loop（持久化）
        self.spawn_loop(&session_id, &session, user_msg, true).await
    }

    // ─── 控制方法 ────────────────────────────────────────────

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

    // ─── 信息查询 ────────────────────────────────────────────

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

    // ─── Legacy Session 管理 ─────────────────────────────────
    // TODO: Task #13 清理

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

        // 复用 spawn_loop
        self.spawn_loop(id, &session, user_msg, true)
            .await
            .map_err(|e| match e {
                ChatError::Internal => StartChatError::SessionNotFound,
                _ => StartChatError::SessionBusy,
            })
    }

    // ─── 内部方法 ────────────────────────────────────────────

    fn ensure_free_session(&self) -> String {
        {
            let guard = self.free_session_id.read().unwrap();
            if let Some(id) = guard.as_ref() {
                if self.session_manager.get_session(id).is_some() {
                    return id.clone();
                }
            }
        }
        let mut guard = self.free_session_id.write().unwrap();
        if let Some(id) = guard.as_ref() {
            if self.session_manager.get_session(id).is_some() {
                return id.clone();
            }
        }
        let mut config = SessionConfig::default();
        config.model = self.registry.default_model().to_string();
        config.allowed_tools = self.tools.all_names();
        let id = self.session_manager.create_ephemeral(config);
        *guard = Some(id.clone());
        id
    }

    fn ensure_focus_session(&self, task_id: &str, task_ctx: &TaskContext) -> String {
        if self.session_manager.get_session(task_id).is_some() {
            return task_id.to_string();
        }
        let mut config = SessionConfig::default();
        config.model = self.registry.default_model().to_string();
        config.allowed_tools = self.tools.all_names();
        config.system_prompt_override = Some(task_ctx.to_prompt_section());
        self.session_manager.create_named(task_id.to_string(), config)
    }

    async fn classify_route(&self, user_msg: &str) -> RouteDecision {
        match &self.db {
            Some(db) => Router::classify(user_msg, db, &self.registry).await,
            None => RouteDecision::DirectAnswer,
        }
    }

    fn apply_route_decision(&self, decision: &RouteDecision) -> Option<TaskContext> {
        match decision {
            RouteDecision::CreateTask { title } => {
                self.db.as_ref().and_then(|db| {
                    match crate::block_system::service::wem::create_active_task(db, title) {
                        Ok(task) => Some(TaskContext {
                            id: task.id.clone(),
                            title: title.clone(),
                            content_md: String::new(),
                        }),
                        Err(e) => {
                            tracing::error!("Failed to create active task: {}", e);
                            None
                        }
                    }
                })
            }
            RouteDecision::ResumeTask { task_id } => {
                self.db.as_ref().and_then(|db| {
                    let _ = crate::block_system::service::wem::activate_task(db, task_id);
                    ContextLoader::load_task(db, task_id).ok()
                })
            }
            RouteDecision::ContinueTask => {
                self.db.as_ref().and_then(|db| {
                    crate::block_system::service::wem::find_active_task(db)
                        .ok()
                        .flatten()
                        .and_then(|task| ContextLoader::load_task(db, &task.id).ok())
                })
            }
            RouteDecision::DirectAnswer => None,
        }
    }

    fn load_task_context(&self, task_id: &str) -> Option<TaskContext> {
        self.db.as_ref().and_then(|db| ContextLoader::load_task(db, task_id).ok())
    }

    async fn spawn_loop(
        &self,
        session_id: &str,
        session: &Arc<tokio::sync::Mutex<crate::agent::session::Session>>,
        user_msg: String,
        persist: bool,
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

        let (provider, _) = self.registry.get(ModelRole::Worker);

        let persist_fn: Arc<dyn Fn(&str, &[Message]) + Send + Sync> = if persist {
            let sm = self.session_manager.clone();
            Arc::new(move |id: &str, msgs: &[Message]| {
                sm.save_messages(id, msgs);
            })
        } else {
            Arc::new(|_: &str, _: &[Message]| {})
        };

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

// ─── 错误类型 ──────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    #[error("Agent is busy")]
    Busy,
    #[error("Task not found")]
    TaskNotFound,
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
