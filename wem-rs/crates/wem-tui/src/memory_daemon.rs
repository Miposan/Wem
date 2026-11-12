//! MemoryDaemon — DaemonApi 的内存实现（测试用，不连网）
//!
//! 包装 AgentRuntime，让 App 的单测不依赖真实 daemon。
//! 与 crate::ws_client::AgentClient（WS 实现）共享同一 DaemonApi 契约。

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::broadcast;

use super::daemon_api::DaemonApi;
use wem_core::agent::SessionManager;
use wem_protocol::event::AgentEvent;
use wem_protocol::message::Message;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::{
    AgentHistoryPage, AgentSnapshot, CreateSessionRequest, RewindPoint, SessionRoster,
    SessionSnapshot, SessionSummary,
};
use wem_protocol::stats::StatsSnapshot;

/// DaemonApi 的内存实现（AgentRuntime + 内存库）
pub struct MemoryDaemon {
    runtime: Arc<SessionManager>,
}

impl MemoryDaemon {
    pub fn new(runtime: Arc<SessionManager>) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl DaemonApi for MemoryDaemon {
    async fn create_session(&self, opts: Option<CreateSessionRequest>) -> Result<String, String> {
        let config = opts.map(Into::into).unwrap_or_default();
        self.runtime.create_session(config)
    }

    async fn start_chat(
        &self,
        session_id: &str,
        message: &str,
        request_id: &str,
        attachments: Vec<String>,
    ) -> Result<broadcast::Receiver<AgentEvent>, String> {
        // 内存直连：先订阅 per-agent 流，再启动，避免测试替身漏掉首事件。
        let mut stream_rx = self
            .runtime
            .get_event_sender(session_id)
            .ok_or_else(|| "会话不存在".to_string())?
            .subscribe();
        let (tx, rx) = broadcast::channel(256);
        tokio::spawn(async move {
            while let Ok(event) = stream_rx.recv().await {
                let _ = tx.send(event.event);
            }
        });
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
        Ok(rx)
    }

    async fn send_to_sub_agent(
        &self,
        session_id: &str,
        agent_id: &str,
        message: &str,
    ) -> Result<(), String> {
        self.runtime
            .send_to_sub_agent(session_id, agent_id, message)
            .await
    }

    async fn resolve_permission(
        &self,
        session_id: &str,
        approval_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String> {
        self.runtime
            .resolve_permission(session_id, approval_id, decision.clone())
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

    async fn list_rewind_points(&self, session_id: &str) -> Result<Vec<RewindPoint>, String> {
        self.runtime
            .list_rewind_points(session_id)
            .await
            .ok_or_else(|| "会话不存在".to_string())
    }

    async fn rewind_conversation(
        &self,
        session_id: &str,
        point_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        self.runtime
            .rewind_conversation(session_id, point_id, reason)
            .await
    }

    async fn search_history(&self, session_id: &str, query: &str) -> Result<Vec<String>, String> {
        self.runtime
            .search_history(session_id, query, 30)
            .await
            .ok_or_else(|| "会话不存在".to_string())
    }

    async fn terminate_task(&self, session_id: &str, task_id: &str) -> Result<bool, String> {
        self.runtime.terminate_task(session_id, task_id).await
    }

    fn set_focus(&self, _session_id: &str) {
        // 内存替身单会话直连，无广播过滤——空操作
    }

    fn clear_focus(&self) {
        // 内存替身没有连接级过滤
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
        self.runtime.destroy_session(session_id).await;
        Ok(())
    }

    async fn abort_session(&self, session_id: &str) -> Result<(), String> {
        self.runtime.abort_session(session_id).await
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

    async fn subscribe_session(&self, session_id: &str) -> Result<SessionSnapshot, String> {
        self.runtime
            .session_view(session_id)
            .await
            .ok_or_else(|| format!("session {session_id} 不存在"))
    }

    async fn subscribe_agent(
        &self,
        session_id: &str,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentSnapshot, String> {
        self.runtime
            .agent_snapshot(session_id, agent_id, cursor, limit)
            .await
            .ok_or_else(|| format!("agent {agent_id} 不存在"))
    }

    async fn agent_history(
        &self,
        session_id: &str,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentHistoryPage, String> {
        self.runtime
            .agent_history(session_id, agent_id, cursor, limit)
            .await
            .ok_or_else(|| format!("agent {agent_id} 不存在"))
    }

    async fn context_inspection(
        &self,
        session_id: &str,
        agent_id: &str,
    ) -> Result<wem_protocol::context::ContextInspection, String> {
        self.runtime
            .get_session(session_id)
            .ok_or_else(|| format!("session {session_id} 不存在"))?
            .context_inspection(agent_id)
            .await
            .ok_or_else(|| format!("agent {agent_id} 不存在"))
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
        self.runtime.agent_log(agent_id, limit)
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
}
