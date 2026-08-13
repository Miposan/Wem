//! DaemonApi — CLI 连接后端的抽象接口
//!
//! App 依赖这个 trait 而非具体实现，从而：
//! - 运行时用 [`crate::tui::ws_client::AgentClient`]（WS 连 daemon）
//! - 测试用 [`crate::tui::memory_daemon::MemoryDaemon`]（内存 SqliteStore + AgentRuntime，不连网）
//!
//! 方法集 = App 需要的能力（agent + knowledge），与后端 ws.rs 的 method 一一对应。

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::broadcast;

use wem_core::agent::permission::{ApprovalDecision, PermissionMode};
use wem_core::agent::provider::Message;
use wem_core::agent::session::{AgentEvent, SessionSummary};
use wem_core::agent::stats::StatsSnapshot;
use wem_core::knowledge::model::{Block, Document};

/// 创建会话的可选参数（对应后端 CreateSessionReq）
pub struct CreateSessionOpts {
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub max_context_tokens: Option<u32>,
    pub system_prompt: Option<String>,
    pub working_dir: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
}

/// CLI 连接后端的抽象接口（WS daemon / 内存测试双实现）
#[async_trait]
pub trait DaemonApi: Send + Sync {
    // ─── agent ─────────────────────────────────────────────

    async fn create_session(&self, opts: Option<CreateSessionOpts>) -> Result<String, String>;

    /// 发消息并订阅流式事件。先订阅再发（避免漏事件）。
    async fn start_chat(
        &self,
        session_id: &str,
        message: &str,
        request_id: &str,
    ) -> Result<broadcast::Receiver<AgentEvent>, String>;

    async fn resolve_permission(
        &self,
        session_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String>;

    async fn abort_session(&self, session_id: &str) -> Result<(), String>;

    async fn list_models(&self) -> Result<Vec<String>, String>;

    async fn list_session_summaries(&self) -> Result<Vec<SessionSummary>, String>;

    async fn get_session(&self, session_id: &str) -> Result<(Vec<Message>, PermissionMode), String>;

    async fn set_session_model(&self, session_id: &str, model: &str) -> Result<(), String>;

    async fn stats(&self) -> Result<StatsSnapshot, String>;

    // ─── knowledge（docs 视图）────────────────────────────

    async fn list_documents(&self) -> Result<Vec<Document>, String>;

    async fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, String>;

    async fn create_document(&self, doc: &Document) -> Result<(), String>;

    async fn delete_document(&self, doc_id: &str) -> Result<(), String>;

    async fn replace_doc_blocks(&self, doc_id: &str, blocks: &[Block]) -> Result<(), String>;
}

/// 便捷别名：共享的 trait 对象。
pub type Daemon = Arc<dyn DaemonApi>;
