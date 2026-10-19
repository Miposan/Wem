//! MemoryDaemon — DaemonApi 的内存实现（测试用，不连网）
//!
//! 包装 AgentRuntime + SqliteStore（内存库），让 App 的单测不依赖真实 daemon。
//! 与 crate::ws_client::AgentClient（WS 实现）共享同一 DaemonApi 契约。

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::broadcast;

use super::daemon_api::DaemonApi;
use wem_core::agent::SessionManager;
use wem_core::knowledge::storage::{BlockStore, DocumentStore, SqliteStore};
use wem_protocol::event::AgentEvent;
use wem_protocol::knowledge::{Block, Document};
use wem_protocol::message::Message;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::{
    CreateSessionRequest, SessionContent, SessionRoster, SessionSummary, SessionView,
};
use wem_protocol::stats::StatsSnapshot;

/// DaemonApi 的内存实现（AgentRuntime + 内存 SqliteStore）
pub struct MemoryDaemon {
    runtime: Arc<SessionManager>,
    store: Arc<SqliteStore>,
}

impl MemoryDaemon {
    pub fn new(runtime: Arc<SessionManager>, store: Arc<SqliteStore>) -> Self {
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
        attachments: Vec<String>,
    ) -> Result<broadcast::Receiver<AgentEvent>, String> {
        // 内存直连：启动 + per-session 直订（不经全局汇聚通道，天然按会话过滤）。
        // delivery 缺省（followUp）——忙时服务端入队
        self.runtime
            .start_chat_stream(
                session_id,
                message.to_string(),
                Some(request_id.to_string()),
                None,
                attachments,
            )
            .await
            .map_err(|e| format!("{e:?}"))?;
        self.runtime
            .subscribe_session_events(session_id)
            .ok_or_else(|| "会话不存在".to_string())
    }

    async fn send_to_agent(
        &self,
        session_id: &str,
        agent_id: &str,
        message: &str,
    ) -> Result<(), String> {
        self.runtime
            .send_to_agent(session_id, agent_id, message)
            .await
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

    async fn resolve_question(
        &self,
        session_id: &str,
        answers: Option<Vec<wem_protocol::event::QuestionAnswer>>,
    ) -> Result<(), String> {
        self.runtime
            .resolve_question(session_id, answers)
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn list_snapshots(
        &self,
        session_id: &str,
    ) -> Result<Vec<(String, String, Vec<String>)>, String> {
        let list = self
            .runtime
            .list_snapshots(session_id)
            .ok_or_else(|| "会话不存在".to_string())?;
        Ok(list
            .into_iter()
            .map(|(id, m)| {
                (
                    id,
                    m.created_at,
                    m.files.into_iter().map(|f| f.path).collect(),
                )
            })
            .collect())
    }

    async fn rewind_to_snapshot(&self, session_id: &str, point: &str) -> Result<usize, String> {
        self.runtime.rewind_to_snapshot(session_id, point).await
    }

    async fn search_history(&self, session_id: &str, query: &str) -> Result<Vec<String>, String> {
        self.runtime
            .search_history(session_id, query, 30)
            .ok_or_else(|| "会话不存在".to_string())
    }

    async fn terminate_task(&self, session_id: &str, task_id: &str) -> Result<bool, String> {
        self.runtime.terminate_task(session_id, task_id).await
    }

    fn set_focus(&self, _session_id: &str) {
        // 内存替身单会话直连，无广播过滤——空操作
    }

    async fn clear_session(&self, session_id: &str) -> Result<(), String> {
        self.runtime.clear_conversation(session_id).await
    }

    async fn dequeue_input(&self, session_id: &str, id: &str) -> Result<String, String> {
        self.runtime.dequeue_input(session_id, id).await
    }

    async fn task_output(
        &self,
        session_id: &str,
        task_id: &str,
        offset: Option<usize>,
    ) -> Result<String, String> {
        self.runtime
            .read_task_output(session_id, task_id, offset)
            .await
    }

    async fn destroy_session(&self, session_id: &str) -> Result<(), String> {
        self.runtime.destroy_session(session_id);
        Ok(())
    }

    async fn abort_session(&self, session_id: &str) -> Result<(), String> {
        self.runtime.abort_session(session_id).await;
        Ok(())
    }

    async fn list_models(&self) -> Result<Vec<String>, String> {
        Ok(self.runtime.list_models())
    }

    async fn list_session_summaries(
        &self,
        workspace: Option<&str>,
    ) -> Result<Vec<SessionSummary>, String> {
        Ok(self.runtime.list_session_summaries(workspace))
    }

    async fn get_session(&self, session_id: &str) -> Result<SessionContent, String> {
        let rt = self
            .runtime
            .get_runtime(session_id)
            .ok_or_else(|| format!("session {session_id} 不存在"))?;
        let guard = rt.lock().await;
        let config = guard.config.clone();
        let cm = guard.context_manager.clone();
        drop(guard);
        Ok(SessionContent {
            messages: cm.lock().await.window_messages(),
            config,
        })
    }

    async fn session_view(&self, session_id: &str) -> Result<SessionView, String> {
        self.runtime
            .session_view(session_id)
            .await
            .ok_or_else(|| format!("session {session_id} 不存在"))
    }

    async fn unload_session(&self, session_id: &str) -> Result<bool, String> {
        Ok(self.runtime.unload_session(session_id).await)
    }

    async fn update_context(
        &self,
        session_id: &str,
        context: &wem_protocol::session::UserContext,
    ) -> Result<(), String> {
        self.runtime
            .update_user_context(session_id, context.clone())
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn set_session_model(&self, session_id: &str, model: &str) -> Result<(), String> {
        self.runtime
            .set_session_model(session_id, model.to_string())
            .await
    }

    async fn stats(&self) -> Result<StatsSnapshot, String> {
        Ok(self.runtime.stats())
    }

    async fn workspace_info(
        &self,
        dir: &str,
    ) -> Result<wem_protocol::project::WorkspaceInfo, String> {
        // 内存替身直接调内核采集（与 daemon 同一份实现，不 mock）
        let path = std::path::PathBuf::from(dir);
        let (name, (git_branch, git_dirty)) = tokio::task::spawn_blocking(move || {
            (
                wem_core::project::project_name(&path),
                wem_core::project::git_status(&path),
            )
        })
        .await
        .map_err(|e| e.to_string())?;
        Ok(wem_protocol::project::WorkspaceInfo {
            name,
            git_branch,
            git_dirty,
        })
    }

    async fn list_permissions(
        &self,
        session_id: &str,
    ) -> Result<Vec<wem_protocol::permission::PermissionRule>, String> {
        self.runtime.list_permissions(session_id).await
    }

    async fn compact(&self, session_id: &str) -> Result<(), String> {
        self.runtime.force_compact(session_id).await
    }

    async fn session_roster(&self, session_id: &str) -> Result<SessionRoster, String> {
        self.runtime
            .session_roster(session_id)
            .await
            .ok_or_else(|| format!("session {session_id} 不存在"))
    }

    async fn agent_log(&self, agent_id: &str, limit: usize) -> Result<Vec<Message>, String> {
        self.runtime
            .agent_log(agent_id, limit)
            .ok_or_else(|| format!("子 agent {agent_id} 无存档"))
    }

    async fn cancel_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        self.runtime.cancel_sub_agent(session_id, agent_id).await
    }

    fn subscribe_sub_events(&self) -> broadcast::Receiver<(String, AgentEvent)> {
        // 测试替身不接实时子流（子 agent 实时观察走 WS 路径单测）——空通道恒不投递
        let (tx, rx) = broadcast::channel(1);
        drop(tx);
        rx
    }

    fn subscribe_roster(&self) -> broadcast::Receiver<(String, SessionRoster)> {
        // 测试替身不接 roster 推送（条的数据源走 WS 路径）——空通道恒不投递
        let (tx, rx) = broadcast::channel(1);
        drop(tx);
        rx
    }

    async fn list_documents(&self) -> Result<Vec<Document>, String> {
        self.store
            .list_all_documents()
            .map_err(|e| format!("{e:?}"))
    }

    async fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, String> {
        self.store.list_blocks(doc_id).map_err(|e| format!("{e:?}"))
    }

    async fn create_document(&self, doc: &Document) -> Result<(), String> {
        self.store
            .create_document(doc)
            .map_err(|e| format!("{e:?}"))
    }

    async fn delete_document(&self, doc_id: &str) -> Result<(), String> {
        self.store
            .delete_document(doc_id)
            .map_err(|e| format!("{e:?}"))
    }

    async fn replace_doc_blocks(&self, doc_id: &str, blocks: &[Block]) -> Result<(), String> {
        self.store
            .replace_doc_blocks(doc_id, blocks)
            .map_err(|e| format!("{e:?}"))
    }
}
