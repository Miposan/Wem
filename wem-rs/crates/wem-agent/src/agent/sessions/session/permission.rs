//! 审批与提问：权限快照、决定路由、用户上下文
//!
//! 变化的理由：人机协作的交互形态会变（审批、提问、环境上下文）。挂起者可能
//! 是主 agent，也可能是任一子 agent——approval_id 是唯一路由键。

use wem_protocol::wire::agent::context::UserContext;
use wem_protocol::wire::agent::event::AgentRunState;
use wem_protocol::wire::agent::permission::ApprovalDecision;

use crate::agent::question::{QuestionReply, QuestionResolution};
use crate::agent::runtime::PendingInteraction;
use crate::agent::sessions::types::{
    ResolvePermissionError, ResolveQuestionError, UpdateContextError,
};

use super::state::Session;

impl Session {
    /// 会话权限快照（/permissions 命令用）：规则（deny 组在前、组内按来源
    /// 优先级）+ 免打扰开关
    pub async fn list_permissions(
        &self,
    ) -> wem_protocol::wire::agent::permission::PermissionSnapshot {
        let runtime = self.runtime();
        let permission = runtime.lock().await.permission.clone();
        permission.lock().await.snapshot()
    }

    // ─── 挂起交互的决定路由 ─────────────────────

    /// 审批决定路由：挂起者可能是主 agent，也可能是任一子 agent。
    /// approval_id 是唯一路由键；只命中和它完全相等的 pending 槽，不按
    /// “第一个挂起项”猜测。
    pub async fn resolve_permission(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ResolvePermissionError> {
        let _lease = self
            .work_lease()
            .await
            .ok_or(ResolvePermissionError::ApprovalChannelClosed)?;
        // 候选 runtime：主 agent 排在最前（它最常挂起，命中就不必走后面的）
        let mut runtimes = self.sub_runtimes().await;
        runtimes.insert(0, self.runtime());
        for runtime in runtimes {
            let mut rt = runtime.lock().await;
            let matched = matches!(
                rt.pending_interaction.as_ref(),
                Some(PendingInteraction::Approval { request, .. })
                    if request.approval_id == approval_id
            );
            if !matched {
                continue;
            }
            let Some(PendingInteraction::Approval { reply, .. }) = rt.pending_interaction.take()
            else {
                unreachable!("matched pending approval must exist");
            };
            if rt.state == AgentRunState::WaitingForUser {
                rt.set_state(AgentRunState::Running);
            }
            return reply
                .send(decision)
                .map_err(|_| ResolvePermissionError::ApprovalChannelClosed);
        }
        Err(ResolvePermissionError::NoPendingApproval)
    }

    /// 回答提问（ask_user 的回执入口，RPC session.resolve_question 调用）：
    /// reply = 每问的答案（按 id 映射）+ 结束原因。结束原因原样带给等待端：
    /// 「用户作答」「超时自动继续」「用户放弃」在工具结果里必须可分辨。
    /// 工具只给主 agent，挂起槽
    /// 只在主 runtime——不必像审批那样遍历成员表
    pub async fn resolve_question(&self, reply: QuestionReply) -> Result<(), ResolveQuestionError> {
        let _lease = self
            .work_lease()
            .await
            .ok_or(ResolveQuestionError::QuestionChannelClosed)?;
        let main_rt = self.runtime();
        let answer = {
            let mut rt = main_rt.lock().await;
            let Some(PendingInteraction::Question { reply, .. }) = rt.pending_interaction.take()
            else {
                return Err(ResolveQuestionError::NoPendingQuestion);
            };
            if rt.state == AgentRunState::WaitingForUser {
                rt.set_state(AgentRunState::Running);
            }
            reply
        };
        let dismissed = reply.resolution == QuestionResolution::Dismissed;
        match answer.send(reply) {
            Ok(()) => Ok(()),
            // 放弃送不出去不算错：等待端已不在（引擎侧窗口到点 / 取消）时它本来
            // 就按放弃收尾，用户的决定没丢；作答送不出去才要让用户知道
            Err(_) if dismissed => Ok(()),
            Err(_) => Err(ResolveQuestionError::QuestionChannelClosed),
        }
    }

    // ─── 环境上下文 ─────────────────────────────

    /// 用户上下文更新（归 ContextManager——环境层）
    pub async fn update_user_context(&self, ctx: UserContext) -> Result<(), UpdateContextError> {
        let _lease = self
            .work_lease()
            .await
            .ok_or(UpdateContextError::SessionClosing)?;
        let runtime = self.runtime();
        runtime
            .lock()
            .await
            .context_manager
            .lock()
            .await
            .set_user_context(ctx);
        Ok(())
    }
}
