//! 用户动作怎么变成后台命令：提交、审批、提问、撤回、模型与终止。
//!
//! 事件怎么落回界面见 events.rs。

use std::time::Instant;

use wem_protocol::wire::agent::event::{QuestionReply, QuestionResolution};
use wem_protocol::wire::agent::permission::ApprovalDecision;
use wem_protocol::wire::agent::run::InboundSource;

use crate::app::async_ops::BackendCommand;
use crate::app::root::agent_comm::Outgoing;
use crate::app::{App, AppPhase, ChatEntry};

impl App {
    /// 把输入框的一次提交交给后台总线。主 agent / 子 agent 仍是同一入口。
    pub(crate) fn request_outgoing(&mut self, outgoing: Outgoing) {
        match outgoing.agent {
            Some(agent_id) => self.request_sub_agent(agent_id, outgoing.text),
            None => self.request_main_agent(outgoing.text),
        }
    }

    pub(crate) fn request_main_agent(&mut self, text: String) {
        // 空白对话：第一句话在这里把会话建出来。建好、订上之后由加载回调把这句话发出去
        //（见 apply_loaded_session）。会话不再由「打开界面」或「点新建」提前创建。
        if self.agent.session_id.is_empty() {
            self.agent.pending_prompt = Some(text);
            let request = wem_protocol::wire::agent::session::CreateSessionRequest {
                model: Some(self.env.model.clone()),
                folder: Some(self.env.working_dir.to_string_lossy().into_owned()),
                ..Default::default()
            };
            let _ = self.request_backend(BackendCommand::CreateSession { request });
            return;
        }
        let session_id = self.agent.session_id.clone();
        let working_dir = self.env.working_dir.clone();
        let _ = self.request_backend(BackendCommand::Chat {
            session_id,
            working_dir,
            text,
        });
    }

    fn request_sub_agent(&mut self, agent_id: String, text: String) {
        let session_id = self.agent.session_id.clone();
        let _ = self.request_backend(BackendCommand::SubAgentChat {
            session_id,
            agent_id,
            text,
        });
        self.needs_redraw = true;
    }

    /// 审批回执进入当前会话的有序 lane；取消中的回执直接丢弃。
    pub(crate) fn request_permission(&mut self, decision: ApprovalDecision) {
        if self.phase == AppPhase::Cancelling {
            return;
        }
        let Some(approval_id) = self
            .agent
            .pending_permission_ctx
            .as_ref()
            .map(|ctx| ctx.approval_id.clone())
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        let session_id = self.agent.session_id.clone();
        if self.request_backend(BackendCommand::Permission {
            session_id,
            approval_id,
            decision,
        }) {
            self.phase = AppPhase::ExecutingTools;
            // 用户刚把控制权交回 agent：静默从现在起算（审批可能已经等了几分钟）
            self.touch_activity();
        }
    }

    /// 审批是最优先的模态：权限请求到达时关掉开着的浮层——否则
    /// 「画面被审批卡盖住、按键却归浮层」的错位（模态优先级只有一份，
    /// 见 App::modal 与 screen 的渲染顺序）。
    pub(super) fn show_permission_request(
        &mut self,
        approval_id: String,
        tool_name: String,
        args: serde_json::Value,
        message: String,
        reason: wem_protocol::wire::agent::permission::DecisionReason,
        suggestions: Vec<wem_protocol::wire::agent::permission::RuleUpdate>,
    ) {
        self.picker.close();
        self.phase = AppPhase::WaitingPermission;
        self.agent.pending_permission_ctx =
            Some(crate::app::PendingPermissionCtx::with_approval_id(
                approval_id,
                tool_name,
                args,
                message.clone(),
                reason,
                suggestions,
            ));
        self.main.chat.push_entry(ChatEntry::SystemInfo {
            text: format!("🔑 {}", message),
        });
        self.main.scroll.auto_follow = true;
    }

    /// 提问答案在按键 / 自动解析处立即提交；single-flight 防止同一 ctx 重复发送。
    pub(crate) fn request_question_answer(&mut self) {
        use crate::app::root::agent_comm::QuestionAnswer;
        if self.phase == AppPhase::Cancelling {
            return;
        }
        let Some(submitted) = self
            .agent
            .pending_question
            .as_ref()
            .and_then(|q| q.submitted.clone())
        else {
            return;
        };
        let reply = match submitted {
            QuestionAnswer::Picked(answers) => QuestionReply {
                answers,
                resolution: QuestionResolution::Answered,
            },
            QuestionAnswer::Auto(answers) => QuestionReply {
                answers,
                resolution: QuestionResolution::Auto,
            },
            // 放弃不带任何答案：模型据结束原因知道这是用户主动放弃，
            // 而不是「用户一题都没选」
            QuestionAnswer::Dismissed => QuestionReply {
                answers: Vec::new(),
                resolution: QuestionResolution::Dismissed,
            },
        };
        let session_id = self.agent.session_id.clone();
        if self.request_backend(BackendCommand::Question { session_id, reply }) {
            self.phase = AppPhase::ExecutingTools;
            // 同上：作答即重新开始等模型的下一步
            self.touch_activity();
        }
    }

    /// 提问的自动解决窗口到点（用户未交互）：按下标 0（推荐项）提交整批答案。
    pub fn maybe_auto_resolve_question(&mut self) {
        let Some(q) = self.agent.pending_question.as_mut() else {
            return;
        };
        if q.interacted || q.submitted.is_some() {
            return;
        }
        let Some(deadline) = q.auto_resolve_at else {
            return;
        };
        if Instant::now() < deadline {
            return;
        }
        // 标 Auto 而不是 Picked：填进去的是推荐项，不是用户的选择
        let answers = q.auto_resolve_answers();
        q.submitted = Some(crate::app::root::agent_comm::QuestionAnswer::Auto(answers));
    }

    /// 提问是否在自动解决倒计时中（run.rs 的 animating 判定）
    pub fn question_auto_counting(&self) -> bool {
        self.agent
            .pending_question
            .as_ref()
            .is_some_and(|q| !q.interacted && q.auto_resolve_at.is_some())
    }

    /// 撤回全部排队输入（Alt+↑）：一次命令内逐条取回，结果统一回填输入框。
    ///
    /// 本地条目不在这里摘除：撤回成功与否由服务端说了算（排队可能已被消费），
    /// 先删本地再 RPC，失败的那一刻用户打的那段字就没了。摘除放在结果回填里，
    /// 与「回填输入框」同一个原子动作。
    pub(crate) fn request_dequeue_all(&mut self) {
        // 只有用户输入可撤回：机器事件（任务完成 / 定时唤醒）没有「取回编辑」
        // 的语义，撤回等于把它们从上下文里删掉——留在队列里照常投递
        let ids: Vec<String> = self
            .agent
            .queued_inputs
            .iter()
            .filter(|q| matches!(q.source, InboundSource::User))
            .map(|q| q.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let session_id = self.agent.session_id.clone();
        let _ = self.request_backend(BackendCommand::Dequeue { session_id, ids });
    }

    /// 切模型的目标由观察视角决定：观察子 agent 时只换它（主 agent 不在观察，
    /// 就不去动它的东西）；主视图 / 任务视图归主 agent——任务不跑模型，
    /// 那时能切的只有会话模型
    pub(crate) fn request_session_model(&mut self, model: String) {
        let session_id = self.agent.session_id.clone();
        let agent_id = match &self.units.observe {
            crate::app::ObserveTarget::Sub(id) => Some(id.clone()),
            _ => None,
        };
        let _ = self.request_backend(BackendCommand::SetModel {
            session_id,
            agent_id,
            model,
        });
    }

    pub(crate) fn request_default_model(&mut self) {
        let model = self.env.model.clone();
        let _ = self.request_backend(BackendCommand::SetDefaultModel { model });
    }

    /// 中止当前会话。取消走并发 lane，不被长 RPC 的有序 lane 挡住。
    pub(crate) fn request_abort(&mut self) {
        self.begin_cancel_epoch();
        let session_id = self.agent.session_id.clone();
        if !session_id.is_empty() {
            let _ = self.request_backend(BackendCommand::Abort { session_id });
        }
        self.main.chat.finalize_streaming();
        self.main.chat.push_entry(ChatEntry::SystemInfo {
            text: "（已取消）".into(),
        });
        self.phase = AppPhase::Cancelling;
        self.agent.cancel_started = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::root::agent_comm::QueuedInput;
    use crate::test_support::test_app;
    use std::time::Duration;

    /// 排队条目夹具：用户输入（最常用的一条来源）
    fn queued(id: &str, text: &str) -> QueuedInput {
        QueuedInput {
            id: id.to_string(),
            text: text.to_string(),
            source: InboundSource::User,
            delivery: wem_protocol::wire::agent::run::DeliveryMode::Steer,
        }
    }

    /// 取消优先：Ctrl+C 已把本轮置为取消中（abort 会让服务端按拒绝收敛这条
    /// 审批），发送路径不得把它覆写回执行态，也不得再提交审批命令。
    #[tokio::test]
    async fn approval_send_is_ignored_while_cancelling() {
        let mut app = test_app().await;
        app.phase = AppPhase::Cancelling;
        app.agent.cancel_started = Some(Instant::now());
        app.request_permission(ApprovalDecision::Deny);
        assert_eq!(app.phase, AppPhase::Cancelling, "取消态不被发送覆写");
        assert!(app.drain_backend_commands().is_empty(), "这一票丢弃，不发");
    }
    /// 提问发送失败回到作答态：面板与答案都还在（ctx 未清、submitted 清空），
    /// 用户可再提交；single-flight 结束后才允许下一次提交。
    #[tokio::test]
    async fn question_send_failure_returns_to_answering() {
        use crate::app::async_ops::{BackendCommand, CommandBus};
        use crate::app::root::agent_comm::{PendingQuestionCtx, QuestionAnswer};
        use wem_protocol::wire::agent::event::{QuestionOption, UserQuestion};

        let mut app = test_app().await;
        let ctx = PendingQuestionCtx {
            questions: vec![UserQuestion {
                id: "a".into(),
                header: "a".into(),
                question: "选哪个".into(),
                detail: None,
                options: vec![QuestionOption {
                    label: "o0".into(),
                    description: String::new(),
                }],
                multi_select: false,
            }],
            current: 0,
            cursor: 0,
            selected: vec![vec![0]],
            custom: vec![None],
            typing: false,
            auto_resolution_ms: None,
            auto_resolve_at: None,
            interacted: true,
            submitted: Some(QuestionAnswer::Picked(vec![])),
            confirm_armed: false,
        };
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(ctx);
        app.request_question_answer();
        let mut bus = CommandBus::spawn(app.agent.client.clone());
        for command in app.drain_backend_commands() {
            assert!(matches!(command.command, BackendCommand::Question { .. }));
            bus.send(command).unwrap();
        }
        let result = bus.test_result().await.expect("后台结果");
        app.apply_backend_result(result);
        let q = app
            .agent
            .pending_question
            .as_ref()
            .expect("失败后面板仍在（ctx 不清）");
        assert!(q.submitted.is_none(), "回到作答态，等用户再提交");
        assert_eq!(app.phase, AppPhase::WaitingQuestion, "仍在等待作答");
        assert!(
            app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::Error { text } if text.contains("回答失败"))),
            "失败要提示一次"
        );
    }
    /// 超时自动解决：回执标 Auto 而不是 Answered——「用户没答、按推荐继续」与
    /// 「用户选了推荐项」在模型和历史眼里必须分得开
    #[tokio::test]
    async fn auto_resolve_marks_reply_as_auto() {
        use crate::app::async_ops::BackendCommand;
        use crate::app::root::agent_comm::QuestionAnswer;

        let mut app = test_app().await;
        let mut ctx = crate::test_support::question_ctx();
        // 截止时刻已过且用户没有任何交互 → 到点自动解决
        ctx.auto_resolve_at = Some(Instant::now() - Duration::from_secs(1));
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(ctx);

        app.maybe_auto_resolve_question();
        assert!(
            matches!(
                app.agent.pending_question.as_ref().unwrap().submitted,
                Some(QuestionAnswer::Auto(_))
            ),
            "超时应落成 Auto"
        );

        app.request_question_answer();
        let reply = app
            .drain_backend_commands()
            .into_iter()
            .find_map(|c| match c.command {
                BackendCommand::Question { reply, .. } => Some(reply),
                _ => None,
            })
            .expect("应发出提问回执");
        assert_eq!(
            reply.resolution,
            QuestionResolution::Auto,
            "结束原因是自动继续"
        );
        assert_eq!(reply.answers.len(), 2, "两题都按推荐项填了答案");
    }
    /// Alt+↑ 撤回要先拿到服务端确认再删本地条目：RPC 失败时那条输入原样留在
    /// 排队区（用户打的那段字不能因为一次失败就消失），并给一次提示
    #[tokio::test]
    async fn dequeue_failure_keeps_the_queued_input() {
        use crate::app::async_ops::CommandBus;

        let mut app = test_app().await;
        // 服务端没有这条排队输入（已被消费 / id 过期）→ dequeue RPC 必然失败
        app.agent.queued_inputs.push(queued("missing", "别丢我"));
        app.request_dequeue_all();
        assert_eq!(
            app.agent.queued_inputs.len(),
            1,
            "请求在途时本地条目还在（删的时机是结果回填）"
        );

        let mut bus = CommandBus::spawn(app.agent.client.clone());
        for command in app.drain_backend_commands() {
            assert!(matches!(command.command, BackendCommand::Dequeue { .. }));
            bus.send(command).expect("命令总线接收");
        }
        let result = tokio::time::timeout(Duration::from_secs(5), bus.result())
            .await
            .expect("后台结果")
            .expect("总线返回结果");
        app.apply_backend_result(result);

        assert_eq!(app.agent.queued_inputs.len(), 1, "失败的条目原样留在排队区");
        assert_eq!(app.agent.queued_inputs[0].text, "别丢我");
        assert!(app.input.text.is_empty(), "没取回就不该往输入框塞东西");
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(text, _)| text.contains("取回失败")),
            "失败要提示一次：{:?}",
            app.toast
        );
    }
}
