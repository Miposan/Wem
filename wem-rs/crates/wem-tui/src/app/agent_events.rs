//! Agent 事件处理 + async 操作（impl App 扩展）
//!
//! 消费 broadcast 通道的 AgentEvent，更新对话状态；处理 pending 的异步操作。

use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use wem_protocol::agent::event::{AgentEvent, Phase, QuestionReply, QuestionResolution};
use wem_protocol::agent::message::{ContentBlock, Message};
use wem_protocol::agent::permission::ApprovalDecision;
use wem_protocol::agent::run::{InboundSource, RunOutcome};
use wem_protocol::agent::session::SessionRoster;

use crate::app::agent_comm::{Outgoing, QueuedInput};
use crate::app::async_ops::BackendCommand;
use crate::app::{App, AppPhase, ChatEntry};

/// 取消硬超时：Cancelling 超过此时长仍未收到 Done/Error，强制回 Idle
/// （abort RPC 可能丢失，不能让 UI 永远停在 Cancelling）
const CANCEL_FORCE_IDLE: Duration = Duration::from_secs(8);
/// 断联放弃阈值：覆盖 WS 客户端的 1-10s 重连退避；超过说明连接长时间
/// 未恢复——放弃本 loop（否则 UI 永久停在等待态）
const DISCONNECT_GIVEUP: Duration = Duration::from_secs(15);

/// 排空 broadcast 接收端：Closed 置 None。返回 (事件, 是否发生过滞后)。
/// 三条事件流（主对话 / roster / 子 agent）共用同一份判定。滞后意味着事件
/// 被丢弃——调用方必须据此重取原子快照：丢一个 RunSettled，UI 就永远卡在
/// 忙碌态（多 agent 时事件量翻倍，滞后概率随之上升）
fn drain_rx<T: Clone>(rx: &mut Option<broadcast::Receiver<T>>) -> (Vec<T>, bool) {
    let Some(r) = rx.as_mut() else {
        return (Vec::new(), false);
    };
    let mut out = Vec::new();
    let mut lagged = false;
    loop {
        match r.try_recv() {
            Ok(v) => out.push(v),
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(broadcast::error::TryRecvError::Closed) => {
                *rx = None;
                break;
            }
            Err(broadcast::error::TryRecvError::Lagged(_)) => {
                lagged = true;
                continue;
            }
        }
    }
    (out, lagged)
}

impl App {
    pub(crate) fn poll_agent_events(&mut self) {
        if !self.agent.client.connected() {
            self.agent.resync_needed = true;
        } else if self.agent.resync_needed && !self.agent.session_id.is_empty() {
            self.agent.resync_needed = false;
            self.request_resume_session(self.agent.session_id.clone());
        }
        self.check_cancel_timeout();
        self.check_connection_lost();
        // 主 agent 事件（主对话流）
        let (events, lagged) = drain_rx(&mut self.agent.rx);
        if lagged {
            // 丢事件 = 状态可能已失真（phase/流式缓冲/名册都可能落后）：
            // 拉一次原子快照重建，而不是带着丢失的事件继续跑
            self.agent.resync_needed = true;
        }
        if !events.is_empty() {
            // 事件到达必重绘（空闲态的 SystemNotice 推送也要显示出来——
            // 空闲 tick 不重绘，靠这个标记唤醒绘制）
            self.needs_redraw = true;
            for event in events {
                self.handle_agent_event(event);
            }
        }
        // 子 agent 事件（观察流）
        self.poll_sub_agent_events();
        // roster 推送（执行单元条）
        self.poll_roster_push();
    }

    /// roster 推送：替换本地名册（条的数据源；过滤当前会话）
    fn poll_roster_push(&mut self) {
        let (pushes, lagged): (Vec<(String, SessionRoster)>, bool) =
            drain_rx(&mut self.agent.roster_rx);
        if lagged {
            // 名册推送本身是全量快照，滞后丢的只是旧版本——但顺带重取一次
            // 快照让观察视图/条一次性对齐，成本极低
            self.agent.resync_needed = true;
        }
        let sid = self.agent.session_id.clone();
        for (session_id, roster) in pushes {
            if session_id == sid {
                // 名册变化 = 有单元被派发 / 收工：静默时钟跟着走
                self.touch_activity();
                // 名册回填子 agent 卡标题（派发参数不进事件流，建卡时可能只有
                // 短 id，这里换成名字/任务首行）
                for e in &roster.sub_agents {
                    let title = roster_title(e);
                    if title.is_empty() {
                        continue;
                    }
                    let title = title.clone();
                    self.main.chat.update_sub_agent(&e.id, |card| {
                        if let ChatEntry::SubAgentCard { title: t, .. } = card
                            && *t != title
                        {
                            *t = title;
                            return true;
                        }
                        false
                    });
                }
                self.units.apply_roster(roster);
                self.needs_redraw = true;
            }
        }
    }

    /// 子 agent 实时事件：追加缓冲 + 主对话插「派发 / 结束」提示条。
    /// 过程文字不进主对话（只在观察视图可见）
    fn poll_sub_agent_events(&mut self) {
        let (sub_events, lagged): (Vec<(String, AgentEvent)>, bool) =
            drain_rx(&mut self.agent.sub_rx);
        if lagged {
            // 子 agent 事件滞后：观察视图可能缺行（工具卡/正文断了）——
            // 拉一次会话快照让观察视图按存档重建
            self.agent.resync_needed = true;
        }
        if sub_events.is_empty() {
            return;
        }
        self.needs_redraw = true;
        // 子 agent 的流式 / 工具事件同样是进展（并行单元的动静也在等它）
        self.touch_activity();
        for (agent_id, event) in sub_events {
            // 还没这个 agent 的卡 → 建一张（卡片自己就是「见过」的记录，
            // 不另存集合：另存一份的下场是落定时清掉、下一个事件又建成新卡，
            // 复活逻辑永远轮不到，同一个 agent 每轮多出一张卡）
            if !self.main.chat.has_sub_agent_card(&agent_id) {
                // 标题优先就地取本地名册（推送可能在这卡建立之前到过——
                // 回填窗口会错过，曾出现卡片一直是短 id 的情况）
                let short = &agent_id[..8.min(agent_id.len())];
                let title = self
                    .units
                    .roster
                    .as_ref()
                    .and_then(|r| r.sub_agents.iter().find(|e| e.id == agent_id))
                    .map(roster_title)
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| format!("子 agent {short}"));
                self.main.chat.push_entry(ChatEntry::SubAgentCard {
                    id: agent_id.clone(),
                    title,
                    done: false,
                    failed: false,
                    tool_count: 0,
                    last_action: "初始化…".into(),
                    started: Instant::now(),
                });
            }
            // 对话内容进子视图（与主对话同一投影）；落定收尾另记。
            // 收口只有一个信号 RunSettled（成功 / 取消 / 失败都发）：把 Error
            // 也算成收口，卡片会先被判失败、再被随后的 RunSettled 判成功
            let settled = matches!(&event, AgentEvent::RunSettled { .. });
            let failed = matches!(
                &event,
                AgentEvent::RunSettled {
                    outcome: RunOutcome::Failed
                }
            );
            // 卡片随事件原地更新：落定转终态；工具事件记计数与最近动作；
            // 其余事件唤醒（待机卡收到新事件即转回运行态）
            if settled {
                self.main.chat.sub_agent_settle(&agent_id, failed);
            } else {
                match &event {
                    AgentEvent::ToolCallBegin { name, .. } => {
                        self.main.chat.sub_agent_tool_begin(&agent_id, name)
                    }
                    AgentEvent::ToolCallEnd { summary, .. } => {
                        self.main.chat.sub_agent_tool_end(&agent_id, summary)
                    }
                    _ => {
                        self.main.chat.sub_agent_revive(&agent_id);
                    }
                }
            }
            // 子 agent 的审批同样要进入可交互模态；回执只带 approval_id，
            // 由 daemon 精确找到这个子 agent 的挂起槽。
            if self.phase != AppPhase::Cancelling
                && let AgentEvent::PermissionRequired {
                    approval_id,
                    tool_name,
                    args,
                    message,
                    reason,
                    suggestions,
                    ..
                } = &event
            {
                self.show_permission_request(
                    approval_id.clone(),
                    tool_name.clone(),
                    args.clone(),
                    message.clone(),
                    reason.clone(),
                    suggestions.clone(),
                );
            }
            let view = self.units.views.entry(agent_id.clone()).or_default();
            view.chat.apply_event(&event);
            // 观察子 agent 时 header 的 ctx% 读这张表：用量是「这个 agent
            // 自己」的事实，主对话的 env 用量不能顶替（否则看到的永远是主
            // agent 的数字）
            if let AgentEvent::Usage {
                request,
                context_used,
                context_max,
                ..
            } = &event
            {
                // 与主视图 env 同口径：窗口占用每条都更新，token 只在服务商
                // 回报了才记
                let usage = self.units.usage.entry(agent_id.clone()).or_default();
                usage.context_used = *context_used;
                usage.context_max = *context_max;
                if let Some(request) = request {
                    usage.total_input_tokens += request.input_tokens as u64;
                    usage.total_cached_input_tokens += request.cached_input_tokens as u64;
                    usage.last_input_tokens = request.input_tokens;
                    usage.last_cached_input_tokens = request.cached_input_tokens;
                }
            }
            if settled {
                view.chat.finalize_streaming();
                view.chat.settle_run_details();
                view.chat.push_entry(ChatEntry::SystemInfo {
                    text: "（本轮结束）".into(),
                });
            }
        }
    }

    /// 收尾本轮计时：清掉起点（耗时显示读 run_started，见输入框标题）。
    /// 三条收尾路径（RunSettled / Error / 取消超时）共用这一处——漏一条，
    /// 下一轮就会带着上一轮的起点，耗时从上一轮开始算
    pub(crate) fn finish_run_timing(&mut self) {
        self.run_started = None;
    }

    fn check_cancel_timeout(&mut self) {
        if self.phase == AppPhase::Cancelling
            && let Some(started) = self.agent.cancel_started
            && started.elapsed() > CANCEL_FORCE_IDLE
        {
            self.phase = AppPhase::Idle;
            self.agent.cancel_started = None;
            self.finish_run_timing();
        }
    }

    /// loop 进行中断联兜底：事件推送与连接解耦后，重连成功即接上事件流
    /// （Done 能到，UI 自然恢复）；断联超过 DISCONNECT_GIVEUP 说明连接
    /// 长时间未恢复——放弃本 loop，否则 UI 永久停在等待态。
    /// 健康连接下此检查零副作用。
    fn check_connection_lost(&mut self) {
        let waiting = matches!(
            self.phase,
            AppPhase::Thinking
                | AppPhase::Streaming
                | AppPhase::ExecutingTools
                | AppPhase::WaitingPermission
                | AppPhase::WaitingQuestion
        );
        if !waiting || self.agent.client.connected() {
            self.agent.disconnected_since = None;
            return;
        }
        let started = *self
            .agent
            .disconnected_since
            .get_or_insert_with(Instant::now);
        if started.elapsed() > DISCONNECT_GIVEUP {
            self.main.chat.finalize_streaming();
            self.main.chat.settle_run_details();
            self.main.chat.push_entry(ChatEntry::Error {
                text: "连接中断，回复已停止（重连后可继续对话）".into(),
            });
            self.agent.disconnected_since = None;
            self.phase = AppPhase::Idle;
            self.finish_run_timing();
        }
    }

    fn handle_agent_event(&mut self, event: AgentEvent) {
        // 主 agent 的每个事件（流式增量 / 工具事件 / 阶段变化 / 用量）都是
        // 「有进展」：静默时钟的唯一打点在事件入口，tick 不打点
        self.touch_activity();
        // 对话内容一律投影，取消中也不例外——取消期间到达的收尾文本与工具卡
        // 都该看得见。此前取消态在投影**之前**就 return：那些事件连卡都建不出来，
        // 随后的 ToolCallEnd 找不到卡只能静默丢弃；而且「什么算对话事件」就
        // 变成了两处判断（apply_event 的域 + 这段白名单）
        self.main.chat.apply_event(&event);
        // 队列记账与「取消中」无关：InputQueued / InputClaimed 只维护排队区，
        // 既不改阶段也不弹浮层。如果把它们一起挡在取消门外面，打断后排队行
        // 就没人销账，界面上一挂到底（实拍「一打断，那条排队消息永远在那」）——
        // 时序上必然如此：客户端先把状态置成取消中，服务端处理完发回执时
        // 客户端还在取消中
        let queue_bookkeeping = matches!(
            &event,
            AgentEvent::InputQueued { .. } | AgentEvent::InputClaimed { .. }
        );
        if !queue_bookkeeping && self.phase == AppPhase::Cancelling {
            // 取消中只认终局事件：其余**编排副作用**（推进阶段、弹审批/提问
            // 浮层）不做——取消是用户发起的，不该被半路事件改回别的状态
            match event {
                AgentEvent::RunSettled { .. } => {
                    self.main.chat.settle_run_details();
                    self.finish_run_timing();
                    self.phase = AppPhase::Idle;
                    self.agent.cancel_started = None;
                }
                AgentEvent::Error { message } => {
                    self.main.chat.settle_run_details();
                    self.main
                        .chat
                        .push_entry(ChatEntry::Error { text: message });
                    self.finish_run_timing();
                    self.phase = AppPhase::Idle;
                    self.agent.cancel_started = None;
                }
                _ => {}
            }
            return;
        }
        // 对话内容投影（文本 / 思考 / 工具调用系）——与子 agent 观察视图
        // 共用同一份（ChatState::apply_event：两处渲染同一结构，投影同源）
        match event {
            // 流式输出不再强制跳底：用户翻看过历史时，新内容从底部增长、
            // 视图保持原位（已在底部则渲染层继续贴底跟随）
            AgentEvent::TextDelta { .. } => self.phase = AppPhase::Streaming,
            AgentEvent::ToolCallBegin { .. } => {
                self.phase = AppPhase::ExecutingTools;
            }
            AgentEvent::ThinkingDelta { .. }
            | AgentEvent::ToolProgress { .. }
            | AgentEvent::ToolCallEnd { .. } => {}
            // 单 loop 结束：UI 无动作；事件为 hook/扩展提供 loop 边界信号
            AgentEvent::LoopEnd => {}
            // 排队可见性：维护排队列表（Alt+↑ 撤回编辑的数据源）。
            // 来源与档位随事件到达——排队区据此写清「这是什么、何时生效」
            AgentEvent::InputQueued {
                id,
                text,
                source,
                delivery,
            } => {
                self.agent.queued_inputs.push(QueuedInput {
                    id,
                    text,
                    source,
                    delivery,
                });
            }
            AgentEvent::InputClaimed { id, source } => {
                // 被服务端消费（真正开跑）：排队区移除 + 此刻才把它转成正式
                // 消息进对话流——排队中不推进对话流（提交路径也没推），所以这里是
                // 「排队输入何时出现在对话里」的**唯一**入口。取回（Alt+↑）走的是
                // RPC（不经事件），此分支只匹配服务端 push 的 InputClaimed
                if let Some(pos) = self.agent.queued_inputs.iter().position(|q| q.id == id) {
                    let queued = self.agent.queued_inputs.remove(pos);
                    // 与历史重建同一份投影：按服务端落库的同一形态（identity 给的
                    // kind + sender，入队时带标签的文本）构造消息，显示决策只在
                    // project_message 里。机器事件（任务完成 / 定时唤醒 / 进度
                    // 报告）在那里投影为 None——进上下文不进对话流
                    let (kind, sender) = source.identity();
                    let message = Message::from_parts(
                        sender,
                        kind,
                        vec![ContentBlock::Text { text: queued.text }],
                    );
                    if let Some(entry) = crate::app::project_message(&message) {
                        // 先落定上一轮的助手回复：followUp 被消费时 loop 在继续、
                        // **不发 RunSettled**，上一轮回复还留在流式缓冲里；而流式
                        // 缓冲渲染在所有 entries **之后**。不先落定，这条消息（entry）
                        // 就会压在上一轮回复上方（用户实拍的问题）。落定后顺序自然正确
                        self.main.chat.finalize_streaming();
                        self.main.chat.push_entry(entry);
                    }
                }
            }
            AgentEvent::StepProgress { step, max_steps } => {
                self.main.chat.step = step;
                self.main.chat.max_steps = max_steps;
            }
            AgentEvent::PhaseChanged { phase } => match phase {
                Phase::PreparingStep => self.phase = AppPhase::Thinking,
                Phase::GeneratingModel => self.phase = AppPhase::Streaming,
                Phase::ExecutingTools => self.phase = AppPhase::ExecutingTools,
                _ => {}
            },
            // 权限审批必须强制跳底：不跳用户看不到审批提示，
            // 对话会卡在 WaitingPermission 无法继续
            AgentEvent::PermissionRequired {
                approval_id,
                tool_name,
                args,
                message,
                reason,
                suggestions,
                ..
            } => {
                self.show_permission_request(
                    approval_id,
                    tool_name,
                    args,
                    message,
                    reason,
                    suggestions,
                );
            }
            AgentEvent::Usage {
                context_used,
                context_max,
                compact,
                by_kind,
                request,
            } => {
                self.env.context_used = context_used;
                self.env.context_max = context_max;
                self.env.compact = compact;
                self.env.by_kind = by_kind;
                // 服务商回报了才记 token：请求发出前的那条只带占用，没有回报。
                // 记了就把上一次的真实数字冲成零，cache 芯片在整个生成期间消失
                if let Some(request) = request {
                    self.env.total_input_tokens += request.input_tokens as u64;
                    self.env.total_output_tokens += request.output_tokens as u64;
                    self.env.total_cached_input_tokens += request.cached_input_tokens as u64;
                    // 单次请求的账（降本看的是这一行：这一轮花了多少、缓存省了多少）
                    self.env.record_request(
                        request.input_tokens,
                        request.cached_input_tokens,
                        request.output_tokens,
                    );
                }
            }
            AgentEvent::SystemNotice { text } => {
                // 系统提示即时显示。流式缓冲非空时不 finalize——通知插在消息流
                // 中间即可，回复继续在缓冲里流（否则被切成两段）。
                // 排队回执不再走这里：daemon 已停发（InputQueued 事件携带
                // 全部排队信息，排队区据此渲染），不需要猜前缀过滤
                if self.main.chat.streaming_text.is_empty()
                    && self.main.chat.streaming_thinking.is_empty()
                {
                    self.main.chat.finalize_streaming();
                }
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("ℹ {text}"),
                });
            }
            // 提问（ask_user）：进入浮层态逐题选择（↑↓ 移动、Enter 确认、Esc 放弃）。
            // auto_resolution_ms 给出自动解决窗口（到点按下标 0 自动提交）
            AgentEvent::UserQuestionRequired {
                questions,
                auto_resolution_ms,
            } => {
                self.phase = AppPhase::WaitingQuestion;
                self.context_view.close();
                let n = questions.len();
                self.agent.pending_question = Some(super::agent_comm::PendingQuestionCtx {
                    questions,
                    current: 0,
                    cursor: 0,
                    selected: vec![Vec::new(); n],
                    custom: vec![None; n],
                    typing: false,
                    auto_resolution_ms,
                    auto_resolve_at: auto_resolution_ms
                        .map(|ms| Instant::now() + Duration::from_millis(ms)),
                    interacted: false,
                    submitted: None,
                    confirm_armed: false,
                });
                self.main.scroll.auto_follow = true;
            }
            AgentEvent::RunSettled { .. } => {
                self.main.chat.finalize_streaming();
                self.main.chat.settle_run_details();
                self.finish_run_timing();
                self.phase = AppPhase::Idle;
                self.agent.cancel_started = None;
            }
            AgentEvent::Error { message } => {
                self.main.chat.finalize_streaming();
                self.main.chat.settle_run_details();
                self.main
                    .chat
                    .push_entry(ChatEntry::Error { text: message });
                self.finish_run_timing();
                self.phase = AppPhase::Idle;
                self.agent.cancel_started = None;
            }
        }
    }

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
            let request = wem_protocol::agent::session::CreateSessionRequest {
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
    fn show_permission_request(
        &mut self,
        approval_id: String,
        tool_name: String,
        args: serde_json::Value,
        message: String,
        reason: wem_protocol::agent::permission::DecisionReason,
        suggestions: Vec<wem_protocol::agent::permission::RuleUpdate>,
    ) {
        self.picker.close();
        self.phase = AppPhase::WaitingPermission;
        self.agent.pending_permission_ctx = Some(super::PendingPermissionCtx::with_approval_id(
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
        use super::agent_comm::QuestionAnswer;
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
        q.submitted = Some(super::agent_comm::QuestionAnswer::Auto(answers));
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
            super::ObserveTarget::Sub(id) => Some(id.clone()),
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

/// 子 agent 卡标题：派发时起的名字优先；没名字取任务摘要首行——
/// 整个任务文本当标题会把卡撑爆，首行足够辨认
fn roster_title(entry: &wem_protocol::agent::session::RosterEntry) -> String {
    if !entry.name.is_empty() {
        entry.name.clone()
    } else {
        entry.summary.lines().next().unwrap_or_default().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_app;

    /// 排队条目夹具：用户输入（最常用的一条来源）
    fn queued(id: &str, text: &str) -> QueuedInput {
        QueuedInput {
            id: id.to_string(),
            text: text.to_string(),
            source: InboundSource::User,
            delivery: wem_protocol::agent::run::DeliveryMode::Steer,
        }
    }

    /// 排队条目被服务端消费（InputClaimed）时，才把它转成正式用户消息进对话流
    #[tokio::test]
    async fn claimed_input_becomes_user_message() {
        let mut app = test_app().await;
        app.agent.queued_inputs.push(queued("q1", "排队消息"));
        app.handle_agent_event(AgentEvent::InputClaimed {
            id: "q1".into(),
            source: InboundSource::User,
        });
        assert!(app.agent.queued_inputs.is_empty(), "排队区应移除该条");
        assert!(
            app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { text } if text == "排队消息")),
            "被消费的排队消息应转成用户消息进对话流"
        );
    }

    /// 实时与历史重建共用同一份投影：同一条子 agent 汇报，InputClaimed
    /// 实时进流与服务端落库形态经 rebuild_entries 读库，投影出的条目必须
    /// 一致——此前的漂移（实时一种样式、重启后另一种）就出在这两条路径
    #[tokio::test]
    async fn claimed_and_rebuilt_projection_agree() {
        let mut app = test_app().await;
        let source = InboundSource::SubAgent {
            id: "sub-1".into(),
            name: "检索员".into(),
        };
        app.agent.queued_inputs.push(QueuedInput {
            id: "q1".into(),
            // 入队文本带来源标签（服务端构造落库消息时加的），与账本一致
            text: "[sub agent 检索员] 找到了三个候选".into(),
            source: source.clone(),
            delivery: wem_protocol::agent::run::DeliveryMode::Steer,
        });
        app.handle_agent_event(AgentEvent::InputClaimed {
            id: "q1".into(),
            source: source.clone(),
        });

        let expected = "🤖 检索员：找到了三个候选";
        assert!(
            matches!(app.main.chat.entries.last(), Some(ChatEntry::SystemInfo { text }) if text == expected),
            "实时路径应投影为带名字的单行"
        );

        // 服务端落库的同一形态（identity + 入队文本）交给历史重建
        let (kind, sender) = source.identity();
        let persisted = Message::from_parts(
            sender,
            kind,
            vec![ContentBlock::Text {
                text: "[sub agent 检索员] 找到了三个候选".into(),
            }],
        );
        let rebuilt = crate::app::session_ops::rebuild_entries(&[persisted]);
        assert!(
            matches!(rebuilt.last(), Some(ChatEntry::SystemInfo { text }) if text == expected),
            "重建路径应投影出同样的条目"
        );
    }

    /// 空闲输入同样先收到入队/销账事件。用户消息只能由 InputClaimed 生成；
    /// 本地提交路径不得再乐观插入一份。
    #[tokio::test]
    async fn queued_and_claimed_input_renders_once() {
        let mut app = test_app().await;
        app.handle_agent_event(AgentEvent::InputQueued {
            id: "q1".into(),
            text: "你好".into(),
            source: InboundSource::User,
            delivery: wem_protocol::agent::run::DeliveryMode::Steer,
        });
        assert!(
            !app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { .. })),
            "InputQueued 只进入排队区，不推进对话流"
        );

        app.handle_agent_event(AgentEvent::InputClaimed {
            id: "q1".into(),
            source: InboundSource::User,
        });
        let count = app
            .main
            .chat
            .entries
            .iter()
            .filter(|e| matches!(e, ChatEntry::UserMessage { text } if text == "你好"))
            .count();
        assert_eq!(count, 1, "同一条输入只能显示一次");
    }

    /// 队列里没有该 id（已被取回）：迟到的 InputClaimed 不误推用户消息
    #[tokio::test]
    async fn claimed_without_queued_entry_is_noop() {
        let mut app = test_app().await;
        app.handle_agent_event(AgentEvent::InputClaimed {
            id: "gone".into(),
            source: InboundSource::User,
        });
        assert!(
            !app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { .. })),
            "无对应排队条目的 InputClaimed 不该产生用户消息"
        );
    }

    /// SystemNotice 直接进对话流——排队回执已由 daemon 停发（InputQueued
    /// 事件携带全部排队信息），这里不再需要猜前缀过滤
    #[tokio::test]
    async fn system_notice_displays_directly() {
        let mut app = test_app().await;
        app.handle_agent_event(AgentEvent::SystemNotice {
            text: "连接已恢复".into(),
        });
        assert!(
            app.main.chat.entries.iter().any(
                |e| matches!(e, ChatEntry::SystemInfo { text } if text.contains("连接已恢复"))
            ),
            "系统提示应直接显示"
        );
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
        use crate::app::agent_comm::{PendingQuestionCtx, QuestionAnswer};
        use crate::app::async_ops::{BackendCommand, CommandBus};
        use wem_protocol::agent::event::{QuestionOption, UserQuestion};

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
        use crate::app::agent_comm::QuestionAnswer;
        use crate::app::async_ops::BackendCommand;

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

    /// 排队消息被消费时，先落定上一轮的助手回复——否则这条用户消息（entry）会
    /// 压在仍在流式缓冲里的上一轮回复（缓冲渲染在所有 entries 之后）上方
    #[tokio::test]
    async fn claimed_input_finalizes_previous_response_first() {
        let mut app = test_app().await;
        // 上一轮回复还在流式缓冲里（followUp 消费时 loop 不发 RunSettled）
        app.main.chat.streaming_text = "上一轮的回复".into();
        app.agent.queued_inputs.push(queued("q1", "排队消息"));
        app.handle_agent_event(AgentEvent::InputClaimed {
            id: "q1".into(),
            source: InboundSource::User,
        });
        assert!(
            app.main.chat.streaming_text.is_empty(),
            "上一轮回复应已落定（流式缓冲清空）"
        );
        let pos = |pred: &dyn Fn(&ChatEntry) -> bool| app.main.chat.entries.iter().position(pred);
        let resp =
            pos(&|e| matches!(e, ChatEntry::AssistantText { text, .. } if text == "上一轮的回复"))
                .expect("上一轮回复应落定为条目");
        let user = pos(&|e| matches!(e, ChatEntry::UserMessage { text } if text == "排队消息"))
            .expect("排队消息应进对话流");
        assert!(
            resp < user,
            "助手回复应排在用户消息之前: 回复@{resp} 用户@{user}"
        );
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

    /// 静默时钟的唯一来源是事件入口：任一事件到达即视为有进展（tick 不打点，
    /// 否则时钟永远在走，「为何在等」永远不出现）
    #[tokio::test]
    async fn event_entry_resets_silence_clock() {
        let mut app = test_app().await;
        app.phase = AppPhase::Streaming;
        app.last_activity = Instant::now() - Duration::from_secs(60);
        assert!(app.stall_reason().is_some(), "静默 60 秒应给出原因");

        app.handle_agent_event(AgentEvent::TextDelta { text: "字".into() });
        assert!(app.stall_reason().is_none(), "增量到达即重新计时");
    }

    /// 请求发出前的那条用量只带占用估算，没有服务商的回报。它不能把上一次
    /// 真实的请求冲掉：否则 cache 芯片在整个生成期间是空的
    #[tokio::test]
    async fn usage_without_a_report_keeps_the_last_request() {
        let mut app = test_app().await;
        app.handle_agent_event(AgentEvent::Usage {
            context_used: 9_000,
            context_max: 10_000,
            compact: Default::default(),
            by_kind: Vec::new(),
            request: Some(wem_protocol::RequestUsage {
                input_tokens: 8_000,
                output_tokens: 100,
                cached_input_tokens: 7_000,
                cache_creation_input_tokens: 0,
            }),
        });
        assert_eq!(app.env.last_cache_hit_percent(), Some(87));

        app.handle_agent_event(AgentEvent::Usage {
            context_used: 9_500,
            context_max: 10_000,
            compact: Default::default(),
            by_kind: Vec::new(),
            request: None,
        });
        assert_eq!(
            app.env.last_cache_hit_percent(),
            Some(87),
            "估算那一条不该冲掉上一次请求"
        );
        assert_eq!(app.env.context_percent(), Some(95), "占用照常更新");
        assert_eq!(app.env.total_input_tokens, 8_000, "没有回报就不记 token");
    }
}
