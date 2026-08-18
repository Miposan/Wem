//! MemoryDaemon — DaemonApi 的内存实现（测试用，不连网）
//!
//! 包装 AgentRuntime + SqliteStore（内存库），让 App 的单测不依赖真实 daemon。
//! 与 crate::ws_client::AgentClient（WS 实现）共享同一 DaemonApi 契约。

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::broadcast;

use super::daemon_api::DaemonApi;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::message::Message;
use wem_core::agent::hub::AgentHub;
use wem_protocol::event::AgentEvent;
use wem_protocol::chat_room::{CreateChatRoomRequest, ChatRoomSummary};
use wem_protocol::stats::StatsSnapshot;
use wem_protocol::knowledge::{Block, Document};
use wem_core::knowledge::storage::{BlockStore, DocumentStore, SqliteStore};

/// DaemonApi 的内存实现（AgentRuntime + 内存 SqliteStore）
pub struct MemoryDaemon {
    runtime: Arc<AgentHub>,
    store: Arc<SqliteStore>,
}

impl MemoryDaemon {
    pub fn new(runtime: Arc<AgentHub>, store: Arc<SqliteStore>) -> Self {
        Self { runtime, store }
    }
}

#[async_trait]
impl DaemonApi for MemoryDaemon {
    async fn create_chat_room(&self, opts: Option<CreateChatRoomRequest>) -> Result<String, String> {
        let config = opts.map(Into::into).unwrap_or_default();
        Ok(self.runtime.create_chat_room(config))
    }

    async fn start_chat(
        &self,
        chat_room_id: &str,
        message: &str,
        request_id: &str,
    ) -> Result<broadcast::Receiver<AgentEvent>, String> {
        // 内存直连：启动 + per-room 直订（不经全局汇聚通道，天然按房间过滤）
        self.runtime
            .start_chat_stream(chat_room_id, message.to_string(), Some(request_id.to_string()))
            .await
            .map_err(|e| format!("{e:?}"))?;
        self.runtime
            .subscribe_room_events(chat_room_id)
            .ok_or_else(|| "房间不存在".to_string())
    }

    async fn resolve_permission(
        &self,
        chat_room_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String> {
        self.runtime
            .resolve_permission(chat_room_id, decision.clone())
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn destroy_chat_room(&self, chat_room_id: &str) -> Result<(), String> {
        self.runtime.destroy_chat_room(chat_room_id);
        Ok(())
    }

    async fn abort_chat_room(&self, chat_room_id: &str) -> Result<(), String> {
        self.runtime.abort_chat_room(chat_room_id);
        Ok(())
    }

    async fn list_models(&self) -> Result<Vec<String>, String> {
        Ok(self.runtime.list_models())
    }

    async fn list_chat_room_summaries(
        &self,
        workspace: Option<&str>,
    ) -> Result<Vec<ChatRoomSummary>, String> {
        Ok(self.runtime.list_chat_room_summaries(workspace))
    }

    async fn list_projects(&self) -> Result<Vec<wem_protocol::project::ProjectSummary>, String> {
        Ok(self.runtime.list_projects())
    }

    async fn get_chat_room(&self, chat_room_id: &str) -> Result<Vec<Message>, String> {
        let session = self
            .runtime
            .get_chat_room(chat_room_id)
            .ok_or_else(|| format!("chat_room {chat_room_id} 不存在"))?;
        let s = session.lock().await;
        Ok(s.messages.clone())
    }

    async fn update_context(
        &self,
        chat_room_id: &str,
        context: &wem_protocol::chat_room::UserContext,
    ) -> Result<(), String> {
        self.runtime
            .update_user_context(chat_room_id, context.clone())
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn set_chat_room_model(&self, chat_room_id: &str, model: &str) -> Result<(), String> {
        self.runtime.set_chat_room_model(chat_room_id, model.to_string()).await
    }

    async fn stats(&self) -> Result<StatsSnapshot, String> {
        Ok(self.runtime.stats())
    }

    async fn list_permissions(
        &self,
        chat_room_id: &str,
    ) -> Result<Vec<wem_protocol::permission::PermissionRule>, String> {
        self.runtime.list_permissions(chat_room_id).await
    }

    async fn compact(&self, chat_room_id: &str) -> Result<(), String> {
        self.runtime.force_compact(chat_room_id).await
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

