//! MemoryDaemon — DaemonApi 的内存实现（测试用，不连网）
//!
//! 包装 AgentRuntime，让 App 的单测不依赖真实 daemon。
//! 与 crate::ws_client::AgentClient（WS 实现）实现同一个 DaemonApi。

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::broadcast;

use wem_agent::agent::SessionRegistry;
use wem_protocol::wire::agent::event::AgentEvent;
use wem_protocol::wire::agent::permission::ApprovalDecision;
use wem_protocol::wire::agent::rewind::RewindPoint;
use wem_protocol::wire::agent::session::{
    CreateSessionRequest, SessionRoster, SessionSnapshot, SessionSummary,
};
use wem_protocol::wire::agent::snapshot::{AgentHistoryPage, TaskOutputResult};

use wem_protocol::wire::agent::stats::StatsSnapshot;

use crate::daemon_api::{DaemonApi, SessionLoadError, StartChatRequest};

/// DaemonApi 的内存实现（AgentRuntime + 内存库）
pub(crate) struct MemoryDaemon {
    runtime: Arc<SessionRegistry>,
}

impl MemoryDaemon {
    pub(crate) fn new(runtime: Arc<SessionRegistry>) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl DaemonApi for MemoryDaemon {
    async fn create_session(&self, opts: Option<CreateSessionRequest>) -> Result<String, String> {
        let config = opts
            .map(super::wire_view::agent_config_from_request)
            .unwrap_or_default();
        self.runtime.create_session(config)
    }

    async fn start_chat(&self, session_id: &str, request: StartChatRequest) -> Result<(), String> {
        self.runtime
            .start_chat_stream(
                session_id,
                request.message,
                Some(request.request_id),
                Some(super::wire_view::delivery_timing(request.delivery)),
                request.attachments,
            )
            .await
            .map_err(|e| format!("{e:?}"))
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
            .resolve_permission(
                session_id,
                approval_id,
                super::wire_view::approval_decision(decision.clone()),
            )
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn resolve_question(
        &self,
        session_id: &str,
        reply: wem_protocol::wire::agent::event::QuestionReply,
    ) -> Result<(), String> {
        self.runtime
            .resolve_question(session_id, question_reply(&reply))
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn list_rewind_points(&self, session_id: &str) -> Result<Vec<RewindPoint>, String> {
        Ok(self
            .runtime
            .list_rewind_points(session_id)
            .await?
            .iter()
            .map(super::wire_view::rewind_point_view)
            .collect())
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

    fn subscribe_events(&self) -> broadcast::Receiver<AgentEvent> {
        // 替身不接实时流：测试驱动事件一律直接喂 handle_agent_event——
        // 这条常驻通道恒不投递
        let (tx, rx) = broadcast::channel(1);
        drop(tx);
        rx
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
    ) -> Result<TaskOutputResult, String> {
        self.runtime
            .read_task_output(session_id, task_id, offset)
            .await
            .map(|output| super::wire_view::task_output_view(output.as_deref()))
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
        folder: Option<&str>,
    ) -> Result<Vec<SessionSummary>, String> {
        Ok(self
            .runtime
            .list_session_summaries(folder)
            .iter()
            .map(super::wire_view::session_summary_view)
            .collect())
    }

    async fn subscribe_session(
        &self,
        session_id: &str,
    ) -> Result<SessionSnapshot, SessionLoadError> {
        let view =
            self.runtime
                .session_snapshot(session_id)
                .await
                .map_err(|error| match error {
                    wem_agent::agent::sessions::SnapshotError::NotFound(_) => {
                        SessionLoadError::NotFound
                    }
                    other => SessionLoadError::Failed(other.to_string()),
                })?;
        Ok(super::wire_view::session_view(&view))
    }

    async fn agent_history(
        &self,
        session_id: &str,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentHistoryPage, String> {
        let page = self
            .runtime
            .agent_history(session_id, agent_id, cursor, limit)
            .await
            .map_err(|e| e.to_string())?;
        Ok(super::wire_view::history_page_view(&page))
    }

    async fn context_snapshot(
        &self,
        session_id: &str,
        agent_id: &str,
    ) -> Result<wem_protocol::wire::agent::context::ContextSnapshot, String> {
        let view = self
            .runtime
            .get_session(session_id)
            .ok_or_else(|| format!("session {session_id} 不存在"))?
            .context_view(agent_id)
            .await?;
        Ok(super::wire_view::context_view(&view, session_id, agent_id))
    }

    async fn update_context(
        &self,
        session_id: &str,
        context: &wem_protocol::wire::agent::context::UserContext,
    ) -> Result<(), String> {
        self.runtime
            .update_user_context(session_id, super::wire_view::user_context(context.clone()))
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn set_session_model(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
        model: &str,
    ) -> Result<(), String> {
        self.runtime
            .set_session_model(session_id, agent_id, model.to_string())
            .await
    }

    async fn stats(&self) -> Result<StatsSnapshot, String> {
        Ok(super::wire_view::stats_view(&self.runtime.stats()))
    }

    async fn folder_info(
        &self,
        dir: &str,
    ) -> Result<wem_protocol::wire::folder_info::FolderInfo, String> {
        // 内存替身直接调内核采集（与 daemon 同一份实现，不 mock）
        let path = std::path::PathBuf::from(dir);
        let (name, (git_branch, git_dirty)) = tokio::task::spawn_blocking(move || {
            (
                wem_agent::folder::folder_name(&path),
                wem_agent::folder::git_status(&path),
            )
        })
        .await
        .map_err(|e| e.to_string())?;
        Ok(wem_protocol::wire::folder_info::FolderInfo {
            name,
            git_branch,
            git_dirty,
        })
    }

    async fn list_permissions(
        &self,
        session_id: &str,
    ) -> Result<wem_protocol::wire::agent::permission::PermissionSnapshot, String> {
        Ok(super::wire_view::permission_snapshot_view(
            &self.runtime.list_permissions(session_id).await?,
        ))
    }

    async fn compact(&self, session_id: &str) -> Result<(), String> {
        self.runtime.force_compact(session_id).await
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

/// 线上回执 → 内核形状：真实 daemon 在接入层做同一件事
///（wem-daemon 的 api::methods::session::question_reply）。内存替身没有那一层，
/// 就地补一次——这个接口对象一端说线上话，另一端认内核的提问词汇
fn question_reply(
    reply: &wem_protocol::wire::agent::event::QuestionReply,
) -> wem_agent::agent::question::QuestionReply {
    use wem_agent::agent::question::{QuestionAnswer, QuestionReply, QuestionResolution};
    use wem_protocol::wire::agent::event::QuestionResolution as WireResolution;

    QuestionReply {
        answers: reply
            .answers
            .iter()
            .map(|answer| QuestionAnswer {
                id: answer.id.clone(),
                selected: answer.selected.clone(),
                custom: answer.custom.clone(),
            })
            .collect(),
        resolution: match reply.resolution {
            WireResolution::Answered => QuestionResolution::Answered,
            WireResolution::Auto => QuestionResolution::Auto,
            WireResolution::Dismissed => QuestionResolution::Dismissed,
        },
    }
}
