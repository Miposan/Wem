//! MemoryDaemon — DaemonApi 的内存实现（测试用，不连网）
//!
//! 包装 AgentRuntime + SqliteStore（内存库），让 App 的单测不依赖真实 daemon。
//! 与 [`crate::tui::ws_client::AgentClient`]（WS 实现）共享同一 [`DaemonApi`] 契约。

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::broadcast;

use super::daemon_api::DaemonApi;
use wem_protocol::permission::{ApprovalDecision, PermissionMode};
use wem_protocol::message::Message;
use wem_core::agent::runtime::AgentRuntimeHub;
use wem_protocol::event::AgentEvent;
use wem_protocol::session::{CreateSessionRequest, SessionSummary};
use wem_protocol::stats::StatsSnapshot;
use wem_protocol::knowledge::{Block, Document};
use wem_core::knowledge::storage::{BlockStore, DocumentStore, SqliteStore};

/// DaemonApi 的内存实现（AgentRuntime + 内存 SqliteStore）
pub struct MemoryDaemon {
    runtime: Arc<AgentRuntimeHub>,
    store: Arc<SqliteStore>,
}

impl MemoryDaemon {
    pub fn new(runtime: Arc<AgentRuntimeHub>, store: Arc<SqliteStore>) -> Self {
        Self { runtime, store }
    }
}

#[async_trait]
impl DaemonApi for MemoryDaemon {
    async fn create_session(&self, opts: Option<CreateSessionRequest>) -> Result<String, String> {
        let config = opts.map(Into::into).unwrap_or_default();
        Ok(self.runtime.create_session(config))
    }

    async fn start_chat(
        &self,
        session_id: &str,
        message: &str,
        request_id: &str,
    ) -> Result<broadcast::Receiver<AgentEvent>, String> {
        self.runtime
            .start_chat_stream(session_id, message.to_string(), Some(request_id.to_string()))
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn resolve_permission(
        &self,
        session_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String> {
        self.runtime
            .resolve_permission(session_id, decision.clone())
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn abort_session(&self, session_id: &str) -> Result<(), String> {
        self.runtime.abort_session(session_id);
        Ok(())
    }

    async fn list_models(&self) -> Result<Vec<String>, String> {
        Ok(self.runtime.list_models())
    }

    async fn list_session_summaries(&self) -> Result<Vec<SessionSummary>, String> {
        Ok(self.runtime.list_session_summaries(None))
    }

    async fn get_session(&self, session_id: &str) -> Result<(Vec<Message>, PermissionMode), String> {
        let session = self
            .runtime
            .get_session(session_id)
            .ok_or_else(|| format!("session {session_id} 不存在"))?;
        let rt = self
            .runtime
            .get_runtime(session_id)
            .ok_or_else(|| format!("runtime {session_id} 不存在"))?;
        let s = session.lock().await;
        let messages = s.messages.clone();
        let mode = rt.lock().await.permission.lock().await.mode();
        Ok((messages, mode))
    }

    async fn set_session_model(&self, session_id: &str, model: &str) -> Result<(), String> {
        self.runtime.set_session_model(session_id, model.to_string()).await
    }

    async fn stats(&self) -> Result<StatsSnapshot, String> {
        Ok(self.runtime.stats())
    }

    async fn list_documents(&self) -> Result<Vec<Document>, String> {
        self.store.list_all_documents().map_err(|e| format!("{e:?}"))
    }

    async fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, String> {
        self.store.list_blocks(doc_id).map_err(|e| format!("{e:?}"))
    }

    async fn create_document(&self, doc: &Document) -> Result<(), String> {
        self.store.create_document(doc).map_err(|e| format!("{e:?}"))
    }

    async fn delete_document(&self, doc_id: &str) -> Result<(), String> {
        self.store.delete_document(doc_id).map_err(|e| format!("{e:?}"))
    }

    async fn replace_doc_blocks(&self, doc_id: &str, blocks: &[Block]) -> Result<(), String> {
        self.store.replace_doc_blocks(doc_id, blocks).map_err(|e| format!("{e:?}"))
    }
}
