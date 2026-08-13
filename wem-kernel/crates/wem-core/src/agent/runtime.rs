//! Agent Runtime — 传输层无关的运行时内核
//!
//! Runtime 是 Agent 子系统的最外层编排器，HTTP handler 直接调用它。
//! 它管理 session 的生命周期、权限审批、事件订阅等，
//! 但不关心上层是 HTTP SSE、WebSocket 还是 CLI。
//!
//! ## 核心职责
//!
//! - **Session 管理**：创建、销毁、列出会话
//! - **Chat 流程**：`start_chat_stream()` 处理并发保护（同一 session 不允许两个 chat 并行），
//!   然后启动 AgentLoop 执行
//! - **权限审批**：`resolve_permission()` 将用户的审批决定传给等待中的 AgentLoop
//! - **事件订阅**：`subscribe_events()` 返回 broadcast receiver，供上层推送
//!
//! ## 并发安全
//!
//! 同一个 session 的 chat 请求是互斥的：
//! - 如果 session 正在 Running 或 WaitingApproval，新请求返回 SessionBusy
//! - 支持 request_id 幂等：如果请求的 request_id 等于当前活跃请求，视为重试，直接订阅现有事件流

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::{broadcast, Mutex};

use crate::agent::loop_runner::AgentLoop;
use crate::agent::model_registry::ModelRegistry;
use crate::agent::permission::{ApprovalDecision, PermissionMode};
use crate::agent::session::{AgentEvent, Session, SessionConfig, SessionManager, SessionState, SessionSummary};
use crate::agent::tools::ToolRegistry;
use crate::repo::Db;

pub struct AgentRuntime {
    session_manager: Arc<SessionManager>,    // 会话管理器（DashMap 存储）
    registry: ModelRegistry,                 // 模型注册表（当前仅单模型）
    tools: Arc<ToolRegistry>,                // 工具注册表
    max_context_tokens: u32,                 // 默认上下文窗口上限
    db: Option<Db>,                          // 数据库实例
    hooks: crate::agent::hooks::HookEngine,  // 生命周期 hooks（from config）
    stats: Arc<crate::agent::stats::AgentStats>, // 全局运行统计（跨 session）
}

impl AgentRuntime {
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

    /// 创建新会话。
    /// 如果未指定 allowed_tools，默认允许所有已注册工具。
    /// 自动去重 allowed_tools 列表。
    pub fn create_session(&self, mut config: SessionConfig) -> String {
        if config.allowed_tools.is_empty() {
            // 未指定 → 允许所有工具
            config.allowed_tools = self.tools.all_names();
        } else {
            // 去重
            let mut seen = HashSet::new();
            config.allowed_tools.retain(|name| seen.insert(name.clone()));
        }
        self.session_manager.create_session(config)
    }

    pub fn list_sessions(&self) -> Vec<String> {
        self.session_manager.list_sessions()
    }

    /// 历史会话摘要（标题派生自首条用户消息 + 消息数 + 时间），供 /resume 展示。
    pub fn list_session_summaries(&self) -> Vec<SessionSummary> {
        let Some(db) = &self.db else { return Vec::new(); };
        let conn = crate::repo::lock_db(db);
        crate::repo::session_repo::list_session_summaries(&conn).unwrap_or_default()
    }

    pub fn destroy_session(&self, id: &str) -> bool {
        self.session_manager.destroy_session(id)
    }

    /// 获取 session 句柄（供 CLI /resume 重建历史条目 + 同步权限模式）。
    pub fn get_session(&self, id: &str) -> Option<Arc<Mutex<Session>>> {
        self.session_manager.get_session(id)
    }

    // ─── Chat ─────────────────────────────────────────────────

    /// 启动一次对话。返回 broadcast receiver 用于接收事件流。
    ///
    /// 并发保护逻辑：
    /// - 如果 session 正在 Running/WaitingApproval 且 request_id 不同 → SessionBusy
    /// - 如果 request_id 相同 → 幂等重试，订阅现有事件流
    /// - 如果 session 空闲 → 正常启动 AgentLoop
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

    /// 取消正在运行的 session。通过 CancellationToken 中断 AgentLoop。
    pub fn abort_session(&self, id: &str) {
        if let Some(cancel) = self.session_manager.get_cancel_token(id) {
            cancel.cancel();
        }
    }

    pub fn subscribe_events(&self, id: &str) -> Option<broadcast::Receiver<AgentEvent>> {
        self.session_manager.get_event_sender(id).map(|tx| tx.subscribe())
    }

    /// 处理用户对工具调用的审批决定。
    /// 通过 oneshot channel 将 approved/denied 传给 AgentLoop 中等待的 handle_ask_permission。
    pub async fn resolve_permission(
        &self,
        id: &str,
        decision: ApprovalDecision,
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
            .send(decision)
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

    // ─── 权限模式 ─────────────────────────────────────────────────

    /// 查询 session 当前权限模式（Wem 固定 Bypass，仅用于展示）。
    pub async fn permission_mode(&self, id: &str) -> Option<PermissionMode> {
        let session = self.session_manager.get_session(id)?;
        let permission = session.lock().await.permission.clone();
        Some(permission.lock().await.mode())
    }

    // ─── 信息查询 ────────────────────────────────────────────────

    pub fn registry(&self) -> &ModelRegistry {
        &self.registry
    }

    /// 全部可路由模型名（/model 命令列出）
    pub fn list_models(&self) -> Vec<String> {
        self.registry.list_models()
    }

    /// 模型是否已注册（有对应端点）
    pub fn resolve_model(&self, model: &str) -> Option<&crate::agent::model_registry::ModelEntry> {
        self.registry.resolve(model)
    }

    /// 全局运行统计快照（/stats 命令 / daemon HTTP 展示）
    pub fn stats(&self) -> crate::agent::stats::StatsSnapshot {
        self.stats.snapshot()
    }

    /// 切换会话模型（路由层：下次 turn 起按新模型路由到对应端点）
    pub async fn set_session_model(&self, id: &str, model: String) -> Result<(), String> {
        let session = self
            .session_manager
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        // 校验模型已注册（无对应端点则拒绝）
        if self.registry.resolve(&model).is_none() {
            return Err(format!("模型 '{model}' 未注册（无对应 provider 端点）"));
        }
        session.lock().await.config.model = model;
        Ok(())
    }

    pub fn db(&self) -> Option<&Db> {
        self.db.as_ref()
    }

    // ─── 内部方法 ────────────────────────────────────────────────

    /// 构造 AgentLoop 并在 tokio task 中启动。
    /// 持久化回调绑定到 SessionManager::save_messages。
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

        let (max_ctx, permission) = {
            let s = session.lock().await;
            (
                s.config.max_context_tokens.unwrap_or(self.max_context_tokens),
                s.permission.clone(),
            )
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

/// 将 request_id 规范化：trim 空白、过滤空字符串。
fn normalize_request_id(request_id: Option<String>) -> Option<String> {
    request_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}
