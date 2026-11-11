//! Agent 事件处理 + async 操作（impl App 扩展）
//!
//! 消费 broadcast 通道的 AgentEvent，更新对话状态；处理 pending 的异步操作。

use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use wem_protocol::event::{AgentEvent, Phase};
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::SessionRoster;

use crate::app::{App, AppPhase, ChatEntry};

/// 取消硬超时：Cancelling 超过此时长仍未收到 Done/Error，强制回 Idle
/// （abort RPC 可能丢失，不能让 UI 永远停在 Cancelling）
const CANCEL_FORCE_IDLE: Duration = Duration::from_secs(8);
/// 断联放弃阈值：覆盖 WS 客户端的 1-10s 重连退避；超过说明连接长时间
/// 未恢复——放弃本 loop（否则 UI 永久停在等待态）
const DISCONNECT_GIVEUP: Duration = Duration::from_secs(15);

/// 请求 id：**跨进程唯一**。daemon 是常驻进程，按 request_id 做幂等去重
/// （滑动窗口 128 条）——客户端若用「每次启动从 1 重来」的序号，重启 TUI
/// 接续同一会话后的前几条消息会复用上次发过的 id，被 daemon 判成重复请求
/// 直接丢弃（用户看到消息进了对话流，实际那一轮根本没跑）。uuid 让去重表
/// 不依赖客户端计数的连续性
fn new_request_id() -> String {
    format!("cli-{}", uuid::Uuid::now_v7())
}

/// 排空 broadcast 接收端：Lagged 跳过、Closed 置 None。三条事件流
///（主对话 / roster / 子 agent）共用同一份判定——此前同段循环写了三遍，
/// 改一处判定要同步三处
fn drain_rx<T: Clone>(rx: &mut Option<broadcast::Receiver<T>>) -> Vec<T> {
    let Some(r) = rx.as_mut() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    loop {
        match r.try_recv() {
            Ok(v) => out.push(v),
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(broadcast::error::TryRecvError::Closed) => {
                *rx = None;
                break;
            }
            Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
        }
    }
    out
}

impl App {
    pub(crate) fn poll_agent_events(&mut self) {
        self.check_cancel_timeout();
        self.check_connection_lost();
        // 主 agent 事件（主对话流）
        let events: Vec<AgentEvent> = drain_rx(&mut self.agent.rx);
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
        let pushes: Vec<(String, SessionRoster)> = drain_rx(&mut self.agent.roster_rx);
        let sid = self.agent.session_id.clone();
        for (session_id, roster) in pushes {
            if session_id == sid {
                // 名册摘要回填子 agent 卡（派发参数不进事件流，id 占位在这里
                // 换成任务描述）
                for e in &roster.sub_agents {
                    if e.summary.is_empty() {
                        continue;
                    }
                    let summary = e.summary.clone();
                    self.main.chat.update_sub_agent(&e.id, |card| {
                        if let ChatEntry::SubAgentCard { summary: s, .. } = card
                            && *s != summary
                        {
                            *s = summary;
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
        let sub_events: Vec<(String, AgentEvent)> = drain_rx(&mut self.agent.sub_rx);
        if sub_events.is_empty() {
            return;
        }
        self.needs_redraw = true;
        for (agent_id, event) in sub_events {
            // 还没这个 agent 的卡 → 建一张（卡片自己就是「见过」的记录，
            // 不另存集合：另存一份的下场是落定时清掉、下一个事件又建成新卡，
            // 复活逻辑永远轮不到，同一个 agent 每轮多出一张卡）
            if !self.main.chat.has_sub_agent_card(&agent_id) {
                // 摘要优先就地取本地名册（推送可能在这卡建立之前到过——
                // 回填窗口会错过，曾出现卡片一直是短 id 的情况）
                let short = &agent_id[..8.min(agent_id.len())];
                let roster_summary = self
                    .units
                    .roster
                    .as_ref()
                    .and_then(|r| r.sub_agents.iter().find(|e| e.id == agent_id))
                    .map(|e| e.summary.clone())
                    .filter(|s| !s.is_empty());
                self.main.chat.push_entry(ChatEntry::SubAgentCard {
                    id: agent_id.clone(),
                    summary: roster_summary.unwrap_or_else(|| format!("子 agent {short}")),
                    done: false,
                    failed: false,
                    tool_count: 0,
                    last_action: "初始化…".into(),
                    started: Instant::now(),
                });
            }
            // 对话内容进子视图（与主对话同一投影）；落定收尾另记
            let settled = matches!(event, AgentEvent::RunSettled | AgentEvent::Error { .. });
            let failed = matches!(event, AgentEvent::Error { .. });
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
            let view = self.units.views.entry(agent_id.clone()).or_default();
            view.chat.apply_event(&event);
            if settled {
                view.chat.finalize_streaming();
                view.chat.push_entry(ChatEntry::SystemInfo {
                    text: "（本轮结束）".into(),
                });
            }
        }
    }

    /// 收尾本轮计时：耗时记进 footer 状态区（不再往主对话流插
    /// 「── 历时 X ──」分隔线——回执类信息不进主流程）
    fn finish_run_timing(&mut self) {
        self.run_had_tools = false;
        if let Some(started) = self.run_started.take() {
            self.last_run_elapsed = Some(started.elapsed());
        }
    }

    fn check_cancel_timeout(&mut self) {
        if self.phase == AppPhase::Cancelling
            && let Some(started) = self.agent.cancel_started
            && started.elapsed() > CANCEL_FORCE_IDLE
        {
            self.phase = AppPhase::Idle;
            self.agent.cancel_started = None;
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
            self.main.chat.push_entry(ChatEntry::Error {
                text: "连接中断，回复已停止（重连后可继续对话）".into(),
            });
            self.agent.disconnected_since = None;
            self.phase = AppPhase::Idle;
        }
    }

    fn handle_agent_event(&mut self, event: AgentEvent) {
        // 对话内容一律投影，取消中也不例外——取消期间到达的收尾文本与工具卡
        // 都该看得见。此前取消态在投影**之前**就 return：那些事件连卡都建不出来，
        // 随后的 ToolCallEnd 找不到卡只能静默丢弃；而且「什么算对话事件」就
        // 变成了两处判断（apply_event 的域 + 这段白名单）
        self.main.chat.apply_event(&event);
        if self.phase == AppPhase::Cancelling {
            // 取消中只认终局事件：其余**编排副作用**（推进阶段、弹审批/提问
            // 浮层）不做——取消是用户发起的，不该被半路事件改回别的状态
            match event {
                AgentEvent::RunSettled => {
                    self.phase = AppPhase::Idle;
                    self.agent.cancel_started = None;
                }
                AgentEvent::Error { message } => {
                    self.main
                        .chat
                        .push_entry(ChatEntry::Error { text: message });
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
                self.run_had_tools = true;
            }
            AgentEvent::ThinkingDelta { .. }
            | AgentEvent::ToolProgress { .. }
            | AgentEvent::ToolCallEnd { .. } => {}
            // 单 loop 结束：UI 无动作；事件为 hook/扩展提供 loop 边界信号
            AgentEvent::LoopEnd => {}
            // 排队可见性：维护排队列表（Alt+↑ 撤回编辑的数据源）
            AgentEvent::InputQueued { id, text } => {
                self.agent.queued_inputs.push((id, text));
            }
            AgentEvent::InputClaimed { id } => {
                // 被服务端消费（真正开跑）：排队区移除 + 此刻才把它转成正式用户
                // 消息进对话流——排队中不推进对话流（提交路径也没推），所以这里是
                // 「排队输入何时出现在对话里」的**唯一**入口。取回（Alt+↑）走的是
                // RPC（不经事件），此分支只匹配服务端 push 的 InputClaimed
                if let Some(pos) = self
                    .agent
                    .queued_inputs
                    .iter()
                    .position(|(qid, _)| *qid == id)
                {
                    let (_, text) = self.agent.queued_inputs.remove(pos);
                    // 先落定上一轮的助手回复：followUp 被消费时 loop 在继续、**不发
                    // RunSettled**，上一轮回复还留在流式缓冲里；而流式缓冲渲染在
                    // 所有 entries **之后**。不先落定，这条用户消息（entry）就会压
                    // 在上一轮回复上方（用户实拍的问题）。落定后顺序自然正确
                    self.main.chat.finalize_streaming();
                    self.main.chat.push_entry(ChatEntry::UserMessage { text });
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
                tool_name,
                args,
                message,
                reason,
                suggestions,
                ..
            } => {
                // 审批是最优先的模态：权限请求到达时关掉开着的浮层——否则
                // 「画面被审批卡盖住、按键却归浮层」的错位（模态优先级只有
                // 一份，见 App::modal 与 screen 的渲染顺序）
                self.picker.close();
                self.phase = AppPhase::WaitingPermission;
                self.agent.pending_approval = None;
                self.agent.pending_permission_ctx = Some(super::PendingPermissionCtx::new(
                    tool_name,
                    args,
                    message.clone(),
                    reason.clone(),
                    suggestions,
                ));
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("🔑 {}", message),
                });
                self.main.scroll.auto_follow = true;
            }
            AgentEvent::Usage {
                input_tokens,
                output_tokens,
                context_used,
                context_max,
                compact,
                by_source,
            } => {
                self.env.total_input_tokens += input_tokens as u64;
                self.env.total_output_tokens += output_tokens as u64;
                self.env.context_used = context_used;
                self.env.context_max = context_max;
                self.env.compact = compact;
                self.env.by_source = by_source;
            }
            AgentEvent::SystemNotice { text } => {
                // 排队回执（服务端「已排队：第 N 位（…）」）由输入框上方的排队区
                // 呈现（InputQueued 驱动），**不进对话流**——否则同一条排队消息在
                // 三处出现（对话流的用户消息 + 排队区 + 这行回执）。其余系统提示
                //（后台任务完成等）照常显示
                if !text.starts_with("已排队：") {
                    // 系统提示即时显示。流式缓冲非空时不 finalize——通知插在消息流
                    // 中间即可，回复继续在缓冲里流（否则被切成两段）
                    if self.main.chat.streaming_text.is_empty()
                        && self.main.chat.streaming_thinking.is_empty()
                    {
                        self.main.chat.finalize_streaming();
                    }
                    self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!("ℹ {text}"),
                    });
                }
            }
            // 提问（ask_user）：进入浮层态逐题选择（↑↓ 移动、Enter 确认、Esc 放弃）。
            // auto_resolution_ms 给出自动解决窗口（到点按下标 0 自动提交）
            AgentEvent::UserQuestionRequired {
                questions,
                auto_resolution_ms,
            } => {
                self.phase = AppPhase::WaitingQuestion;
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
                });
                self.main.scroll.auto_follow = true;
            }
            AgentEvent::RunSettled => {
                self.main.chat.finalize_streaming();
                self.finish_run_timing();
                self.phase = AppPhase::Idle;
                self.agent.cancel_started = None;
            }
            AgentEvent::Error { message } => {
                self.main.chat.finalize_streaming();
                self.main
                    .chat
                    .push_entry(ChatEntry::Error { text: message });
                self.finish_run_timing();
                self.phase = AppPhase::Idle;
                self.agent.cancel_started = None;
            }
        }
    }

    /// 发送待发送的输入（tick 消费 pending_outgoing）：按目标分派到主 agent 或子 agent
    pub async fn send_pending_outgoing(&mut self) {
        let Some(out) = self.agent.pending_outgoing.take() else {
            return;
        };
        match out.agent {
            Some(agent) => self.send_to_sub_agent(&agent, &out.text).await,
            None => self.send_to_main_agent(out.text).await,
        }
    }

    /// 发给主 agent：跟随到自己的消息、解析附件、注入 IDE 上下文、起一轮 loop
    async fn send_to_main_agent(&mut self, text: String) {
        // 用户主动发送自己的消息：跟随到自己的消息（区别于"新内容被动到达"）
        self.main.scroll.auto_follow = true;
        // @图片路径 → 附件（TUI 的多模态入口：终端没有拖拽/剪贴板图通道，
        // 文本路径是唯一入口）；拆出的 token 不再进消息文本
        let (text, attachments) = super::split_image_refs(&text, &self.env.working_dir);
        // 空内容不允许发出（UI 已拦，这里兜底防内部路径把空消息送进 loop；
        // 空文本但有附件 = 只发图，放行）
        if text.trim().is_empty() && attachments.is_empty() {
            self.phase = crate::app::AppPhase::Idle;
            return;
        }
        // 环境信息（IDE/权限模式/git/工作目录）不再拼进消息文本——历史污染。
        // IDE 上下文经 update_context 进 ContextManager 环境层；其余由服务端采集
        // （初始快照进 system，变化走 <environment-update> 消息注入）。
        let ide_context =
            crate::ide_context::fetch_ide_context(&self.env.working_dir.to_string_lossy()).await;
        if let Some(ide) = &ide_context {
            use wem_protocol::injection::ContextFragment as _;
            let _ = self
                .agent
                .client
                .update_context(
                    &self.agent.session_id,
                    &wem_protocol::session::UserContext {
                        ide_context: Some(ide.render()),
                    },
                )
                .await;
        }
        let request_id = new_request_id();
        match self
            .agent
            .client
            .start_chat(&self.agent.session_id, &text, &request_id, attachments)
            .await
        {
            // 忙时投递（服务端入队）会返回新订阅——保留现有接收端不换：
            // 换新订阅会丢掉替换瞬间还在管道里的事件（视觉上少几帧流式）
            Ok(rx) => {
                self.run_started = Some(Instant::now());
                self.run_had_tools = false;
                if self.agent.rx.is_none() {
                    self.agent.rx = Some(rx);
                }
            }
            Err(e) => {
                self.main.chat.push_entry(ChatEntry::Error {
                    text: format!("启动对话失败：{e}"),
                });
                self.phase = AppPhase::Idle;
            }
        }
    }

    /// 发给某个子 agent（观察它时输入栏的落点）：走 session.send_to_sub_agent RPC，
    /// 错误回显在该子 agent 的观察视图里（用户正看着它）
    async fn send_to_sub_agent(&mut self, agent: &str, text: &str) {
        if let Err(e) = self
            .agent
            .client
            .send_to_sub_agent(&self.agent.session_id, agent, text)
            .await
            && let Some(view) = self.units.views.get_mut(agent)
        {
            view.chat.push_entry(ChatEntry::Error {
                text: format!("发送给子 agent 失败：{e}"),
            });
        }
        self.needs_redraw = true;
    }

    pub async fn send_pending_approval(&mut self) {
        let Some(decision) = self.agent.pending_approval.take() else {
            return;
        };
        // 取消优先：Ctrl+C 已把本轮置为取消中（abort 会让服务端把这条审批按
        // 拒绝收敛）。发送路径若照常写 phase，会把取消态覆写成执行态——
        // 8 秒强制回空闲的兜底只在 Cancelling 生效，就此失效
        if self.phase == AppPhase::Cancelling {
            return;
        }
        let label = match &decision {
            ApprovalDecision::AllowOnce => "✓ 已允许".to_string(),
            ApprovalDecision::AllowAlways { .. } => "✓ 已允许（始终）".to_string(),
            ApprovalDecision::Deny => "✗ 已拒绝".to_string(),
            ApprovalDecision::DenyAlways { .. } => "✗ 已拒绝（始终）".to_string(),
        };
        self.phase = AppPhase::ExecutingTools;
        match self
            .agent
            .client
            .resolve_permission(&self.agent.session_id, &decision)
            .await
        {
            Ok(()) => {
                self.agent.pending_permission_ctx = None;
                self.main
                    .chat
                    .push_entry(ChatEntry::SystemInfo { text: label });
            }
            Err(e) => {
                // 回退等待态但**不重臂**：写回 pending_approval 会让 tick 每轮
                // 自动重发（断线时 500ms 一条错误刷屏）。卡片与 ctx 都还在，
                // 用户再按一次即重发——失败的语义是「提示一次，等你重试」
                self.phase = AppPhase::WaitingPermission;
                self.main.chat.push_entry(ChatEntry::Error {
                    text: format!("审批失败：{e}（请再按一次）"),
                });
            }
        }
    }

    /// 发送提问的回答（tick 消费 ctx.submitted）。成功才清掉整个 ctx；
    /// 失败回到作答态（ctx 与答案都还在，用户可再提交）——「已答待发」与
    /// 「答题中」是同一份数据的两个阶段，UI 判据跟着数据走
    pub async fn send_pending_question(&mut self) {
        use super::agent_comm::QuestionAnswer;
        let Some(submitted) = self
            .agent
            .pending_question
            .as_ref()
            .and_then(|q| q.submitted.clone())
        else {
            return;
        };
        if self.phase == AppPhase::Cancelling {
            return;
        }
        let (answers, label) = match &submitted {
            QuestionAnswer::Picked(a) => (Some(a.clone()), format!("✓ 已回答（{} 问）", a.len())),
            QuestionAnswer::Dismissed => (None, "（放弃作答）".to_string()),
        };
        self.phase = AppPhase::ExecutingTools;
        match self
            .agent
            .client
            .resolve_question(&self.agent.session_id, answers)
            .await
        {
            Ok(()) => {
                self.agent.pending_question = None;
                self.main
                    .chat
                    .push_entry(ChatEntry::SystemInfo { text: label });
            }
            Err(e) => {
                self.phase = AppPhase::WaitingQuestion;
                if let Some(q) = self.agent.pending_question.as_mut() {
                    q.submitted = None; // 回到作答态：面板回来、答案还在
                }
                self.main.chat.push_entry(ChatEntry::Error {
                    text: format!("回答失败：{e}（请再按一次）"),
                });
            }
        }
    }

    /// 提问的自动解决窗口到点（用户未交互）：按下标 0（推荐项）自动提交整批答案。
    /// 由 tick 每帧调（对标 Codex 的 auto-resolution：非阻塞问题不干等）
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
        let answers = q.auto_resolve_answers();
        q.submitted = Some(super::agent_comm::QuestionAnswer::Picked(answers));
    }

    /// 提问是否在自动解决倒计时中（run.rs 的 animating 判定：到点前要持续重绘倒计时）
    pub fn question_auto_counting(&self) -> bool {
        self.agent
            .pending_question
            .as_ref()
            .is_some_and(|q| !q.interacted && q.auto_resolve_at.is_some())
    }

    /// 撤回全部排队输入（Alt+↑）：逐条调 dequeue RPC 取回文本，追加进
    /// 输入框（不覆盖现有草稿）。已被消费的条目静默跳过
    pub async fn apply_pending_dequeue(&mut self) {
        if !self.agent.pending_dequeue_all {
            return;
        }
        self.agent.pending_dequeue_all = false;
        // 先整体清空排队区（取回后这些条目无论 RPC 成败都不该再显示；清空也
        // 防止：取回失败的条目残留在列表里，日后同 id 的 InputClaimed 一到就被
        // 误当成「已发送」推进对话流）
        let queued: Vec<(String, String)> = std::mem::take(&mut self.agent.queued_inputs);
        let mut texts = Vec::new();
        for (id, _) in queued {
            if let Ok(t) = self
                .agent
                .client
                .dequeue_input(&self.agent.session_id, &id)
                .await
            {
                texts.push(t);
            }
        }
        if !texts.is_empty() {
            self.input.insert_text(&texts.join("\n\n"));
            self.main.chat.push_entry(ChatEntry::SystemInfo {
                text: format!(
                    "已取回 {} 条排队消息（在输入框，可编辑后重发）",
                    texts.len()
                ),
            });
        }
    }

    pub async fn apply_pending_model(&mut self) {
        let Some(model) = self.agent.pending_model.take() else {
            return;
        };
        match self
            .agent
            .client
            .set_session_model(&self.agent.session_id, &model)
            .await
        {
            Ok(()) => {
                self.env.model = model.clone();
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("✓ 模型切换 → {}", model),
                });
            }
            Err(e) => self.main.chat.push_entry(ChatEntry::Error { text: e }),
        }
    }

    /// 把当前模型写为全局默认（wem.json default_model）：/model 只切本会话，
    /// 这条让新会话也用上它。走 agent.config.write（只覆盖 default_model，
    /// 其余字段由 daemon 原样保留）
    pub async fn apply_pending_default_model(&mut self) {
        if !std::mem::take(&mut self.agent.pending_default_model) {
            return;
        }
        let model = self.env.model.clone();
        let payload = serde_json::json!({ "default_model": model });
        match self.agent.client.write_agent_settings(&payload).await {
            Ok(()) => {
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("✓ 已设为全局默认模型 → {model}（新会话生效）"),
                });
            }
            Err(e) => self.main.chat.push_entry(ChatEntry::Error { text: e }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_app;

    /// 请求 id 唯一且不随进程重启复用：daemon 常驻按 id 幂等去重，
    /// 「每次启动从 1 重来」的序号会让重启接续会话后的消息被判重复丢弃
    #[test]
    fn request_ids_are_unique_across_calls() {
        let a = new_request_id();
        let b = new_request_id();
        assert!(a.starts_with("cli-"), "{a}");
        assert_ne!(a, b, "每次都要新 id");
    }

    /// 排队条目被服务端消费（InputClaimed）时，才把它转成正式用户消息进对话流
    #[tokio::test]
    async fn claimed_input_becomes_user_message() {
        let mut app = test_app().await;
        app.agent
            .queued_inputs
            .push(("q1".into(), "排队消息".into()));
        app.handle_agent_event(AgentEvent::InputClaimed { id: "q1".into() });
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

    /// 空闲输入同样先收到入队/销账事件。用户消息只能由 InputClaimed 生成；
    /// 本地提交路径不得再乐观插入一份。
    #[tokio::test]
    async fn queued_and_claimed_input_renders_once() {
        let mut app = test_app().await;
        app.handle_agent_event(AgentEvent::InputQueued {
            id: "q1".into(),
            text: "你好".into(),
        });
        assert!(
            !app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { .. })),
            "InputQueued 只进入排队区，不推进对话流"
        );

        app.handle_agent_event(AgentEvent::InputClaimed { id: "q1".into() });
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
        app.handle_agent_event(AgentEvent::InputClaimed { id: "gone".into() });
        assert!(
            !app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { .. })),
            "无对应排队条目的 InputClaimed 不该产生用户消息"
        );
    }

    /// 排队回执（「已排队：…」）不进对话流（由排队区呈现）；其它系统提示照常
    #[tokio::test]
    async fn queue_notice_not_echoed_but_others_are() {
        let mut app = test_app().await;
        app.handle_agent_event(AgentEvent::SystemNotice {
            text: "已排队：第 1 位（本任务结束后接续）".into(),
        });
        assert!(
            !app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::SystemInfo { .. })),
            "排队回执不该进对话流"
        );
        app.handle_agent_event(AgentEvent::SystemNotice {
            text: "后台任务完成".into(),
        });
        assert!(
            app.main.chat.entries.iter().any(
                |e| matches!(e, ChatEntry::SystemInfo { text } if text.contains("后台任务完成"))
            ),
            "其余系统提示照常显示"
        );
    }

    /// 取消优先：Ctrl+C 已把本轮置为取消中（abort 会让服务端按拒绝收敛这条
    /// 审批），发送路径不得把它覆写回执行态——否则 8 秒强制回空闲的兜底失效
    #[tokio::test]
    async fn approval_send_is_ignored_while_cancelling() {
        let mut app = test_app().await;
        app.phase = AppPhase::Cancelling;
        app.agent.cancel_started = Some(Instant::now());
        app.agent.pending_approval = Some(ApprovalDecision::Deny);
        app.send_pending_approval().await;
        assert_eq!(app.phase, AppPhase::Cancelling, "取消态不被发送覆写");
        assert!(app.agent.pending_approval.is_none(), "这一票丢弃，不发");
    }

    /// 提问发送失败回到作答态：面板与答案都还在（ctx 未清、submitted 清空），
    /// 用户可再提交；不重臂 pending —— 否则每 tick 自动重试、错误刷屏
    #[tokio::test]
    async fn question_send_failure_returns_to_answering() {
        use crate::app::agent_comm::{PendingQuestionCtx, QuestionAnswer};
        use wem_protocol::event::{QuestionOption, UserQuestion};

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
        };
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(ctx);
        // 内存替身没有挂起的提问 → RPC 失败，走的正是回退路径
        app.send_pending_question().await;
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

    /// 排队消息被消费时，先落定上一轮的助手回复——否则这条用户消息（entry）会
    /// 压在仍在流式缓冲里的上一轮回复（缓冲渲染在所有 entries 之后）上方
    #[tokio::test]
    async fn claimed_input_finalizes_previous_response_first() {
        let mut app = test_app().await;
        // 上一轮回复还在流式缓冲里（followUp 消费时 loop 不发 RunSettled）
        app.main.chat.streaming_text = "上一轮的回复".into();
        app.agent
            .queued_inputs
            .push(("q1".into(), "排队消息".into()));
        app.handle_agent_event(AgentEvent::InputClaimed { id: "q1".into() });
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
}
