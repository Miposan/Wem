//! 会话域的对外数据形状 — 错误类型 + 响应摘要
//!
//! 这些类型没有行为归属，是本域对外接口的返回形状：api 层和 daemon
//! 消费它们。有行为归属的类型各跟其概念同文件（Session 在 session.rs、
//! AgentMessageLog 在 agent_message_log.rs），这里只收接口形状。

use serde::Serialize;

// ─── 启动一轮对话的错误 ────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum StartChatError {
    #[error("Session not found")]
    SessionNotFound,
    #[error("Session is already running")]
    SessionBusy,
    #[error("Duplicate request")]
    DuplicateRequestId,
    #[error("Event log write failed: {0}")]
    EventLog(String),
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

/// 回答提问（session.resolve_question）的失败
#[derive(Debug, thiserror::Error)]
pub enum ResolveQuestionError {
    #[error("Session not found")]
    SessionNotFound,
    #[error("No pending question")]
    NoPendingQuestion,
    #[error("Question channel closed")]
    QuestionChannelClosed,
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateContextError {
    #[error("Session not found")]
    SessionNotFound,
    #[error("Session is closing")]
    SessionClosing,
}

/// 读模型查询（会话快照 / agent 快照 / agent 历史）的失败：对象不存在，
/// 或底层存储读取失败——RPC 层据此区分 NOT_FOUND 与 INTERNAL，
/// 不把存储故障伪装成「不存在」
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error("{0} 不存在")]
    NotFound(String),
    #[error("读取失败: {0}")]
    Storage(String),
}

// ─── reload 结果摘要（RPC 应答 + config_info 更新的数据源）─────

#[derive(Debug, Clone, Serialize)]
pub struct ReloadSummary {
    pub default_model: String,
    pub default_provider: String,
    pub provider_count: usize,
    pub max_tokens: u32,
}

// ─── 历史会话摘要（列表 / 恢复用）─────────────────────────────

/// sessions 表索引行的读模型。出线那份在 wem-protocol，由 daemon 投影。
#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub message_count: u64,
    /// 文件夹路径（None = 全局 session）
    pub folder: Option<String>,
}
