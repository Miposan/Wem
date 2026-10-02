//! Agent 事件处理 + async 操作（impl App 扩展）
//!
//! 消费 broadcast 通道的 AgentEvent，更新对话状态；处理 pending 的异步操作。

use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use wem_protocol::permission::ApprovalDecision;
use wem_protocol::event::{AgentEvent, Phase};

use crate::app::{App, AppPhase, ChatEntry, ToolCallStatus, format_args_json};

/// 取消硬超时：Cancelling 超过此时长仍未收到 Done/Error，强制回 Idle
/// （abort RPC 可能丢失，不能让 UI 永远停在 Cancelling）
const CANCEL_FORCE_IDLE: Duration = Duration::from_secs(8);
/// 断联放弃阈值：覆盖 WS 客户端的 1-10s 重连退避；超过说明连接长时间
/// 未恢复——放弃本 loop（否则 UI 永久停在等待态）
const DISCONNECT_GIVEUP: Duration = Duration::from_secs(15);

impl App {
    pub(crate) fn poll_agent_events(&mut self) {
        self.check_cancel_timeout();
        self.check_connection_lost();
        // 主 agent 事件（主对话流）
        let events: Vec<AgentEvent> = match &mut self.agent.rx {
            Some(rx) => {
                let mut collected = Vec::new();
                loop {
                    match rx.try_recv() {
                        Ok(event) => collected.push(event),
                        Err(broadcast::error::TryRecvError::Empty) => break,
                        Err(broadcast::error::TryRecvError::Closed) => { self.agent.rx = None; break; }
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                    }
                }
                collected
            }
            None => Vec::new(),
        };
        if !events.is_empty() {
            // 事件到达必重绘（空闲态的 SystemNotice 推送也要显示出来——
            // 空闲 tick 不重绘，靠这个标记唤醒绘制）
            self.needs_redraw = true;
            for event in events { self.handle_agent_event(event); }
        }
        // 子 agent 事件（观察流）
        self.poll_sub_agent_events();
    }

    /// 子 agent 实时事件：追加缓冲 + 主对话插「派发 / 结束」提示条。
    /// 过程文字不进主对话（只在 /agents 二级视图可见）
    fn poll_sub_agent_events(&mut self) {
        let sub_events: Vec<(String, AgentEvent)> = match &mut self.agent.sub_rx {
            Some(rx) => {
                let mut collected = Vec::new();
                loop {
                    match rx.try_recv() {
                        Ok(e) => collected.push(e),
                        Err(broadcast::error::TryRecvError::Empty) => break,
                        Err(broadcast::error::TryRecvError::Closed) => { self.agent.sub_rx = None; break; }
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                    }
                }
                collected
            }
            None => Vec::new(),
        };
        if sub_events.is_empty() { return; }
        self.needs_redraw = true;
        for (agent_id, event) in sub_events {
            // 首次见到该 agent 的事件 → 派发提示条（防重）
            if self.sub_agents.notified.insert(agent_id.clone()) {
                self.push_notice(format!("↳ 子 agent [{agent_id}] 已派发"));
            }
            let buf = self.sub_agents.buffers.entry(agent_id.clone()).or_default();
            let settled = crate::app::sub_agents::agent_event_append(buf, &event);
            if settled {
                // 落定：结束提示条 + 解除派发标记（同一 id 可再次派发）
                self.sub_agents.notified.remove(&agent_id);
                self.push_notice(format!("↳ 子 agent [{agent_id}] 已结束"));
            }
        }
    }

    /// 主对话插提示条（对齐 SystemNotice 的插入时机：流式非空时不打断，
    /// 插在流式缓冲之前）
    fn push_notice(&mut self, text: String) {
        if self.chat.streaming_text.is_empty() && self.chat.streaming_thinking.is_empty() {
            self.chat.finalize_streaming();
        }
        self.chat.push_entry(ChatEntry::SystemInfo { text });
    }

    fn check_cancel_timeout(&mut self) {
        if self.phase == AppPhase::Cancelling
            && let Some(started) = self.agent.cancel_started
                && started.elapsed() > CANCEL_FORCE_IDLE {
                    self.phase = AppPhase::Idle;
                    self.agent.rx = None;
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
            AppPhase::Thinking | AppPhase::Streaming | AppPhase::ExecutingTools | AppPhase::WaitingPermission
        );
        if !waiting || self.agent.client.connected() {
            self.agent.disconnected_since = None;
            return;
        }
        let started = *self.agent.disconnected_since.get_or_insert_with(Instant::now);
        if started.elapsed() > DISCONNECT_GIVEUP {
            self.chat.finalize_streaming();
            self.chat.push_entry(ChatEntry::Error {
                text: "连接中断，回复已停止（重连后可继续对话）".into(),
            });
            self.agent.rx = None;
            self.agent.disconnected_since = None;
            self.phase = AppPhase::Idle;
        }
    }

    fn handle_agent_event(&mut self, event: AgentEvent) {
        if self.phase == AppPhase::Cancelling {
            match event {
                AgentEvent::RunSettled => { self.phase = AppPhase::Idle; self.agent.rx = None; self.agent.cancel_started = None; }
                AgentEvent::Error { message } => { self.chat.push_entry(ChatEntry::Error { text: message }); self.phase = AppPhase::Idle; self.agent.rx = None; self.agent.cancel_started = None; }
                _ => {}
            }
            return;
        }
        match event {
            // 流式输出不再强制跳底：用户翻看过历史时，新内容从底部增长、
            // 视图保持原位（已在底部则渲染层继续贴底跟随）
            AgentEvent::TextDelta { text } => { self.chat.streaming_text.push_str(&text); self.phase = AppPhase::Streaming; }
            AgentEvent::ThinkingDelta { text } => { self.chat.streaming_thinking.push_str(&text); }
            AgentEvent::ToolCallBegin { id, name, args } => {
                let args_str = format_args_json(&args);
                let summary = if args_str.len() > 80 { format!("{}...", &args_str[..args_str.floor_char_boundary(80)]) } else { args_str };
                self.chat.finalize_streaming();
                self.chat.push_entry(ChatEntry::ToolCard {
                    id, name, args_summary: summary,
                    status: ToolCallStatus::Running, result: None,
                    summary: None, progress: None,
                    started: std::time::Instant::now(),
                });
                self.phase = AppPhase::ExecutingTools;
            }
            AgentEvent::ToolProgress { call_id, text } => {
                // 工具执行中的进度（emit 出口）：写进对应卡的进度行，不进消息流
                self.chat.set_tool_progress(&call_id, text);
            }
            AgentEvent::ToolCallEnd { id, result_summary, summary, is_error } => {
                // 摘要直接用工具自报的 summary（客户端不按工具名分派；
                // 历史重建的卡没有 summary，渲染层退回按名计算）
                self.chat.finish_tool(&id, result_summary, is_error, summary);
            }
            // 单 loop 结束：UI 无动作；事件为 hook/扩展提供 loop 边界信号
            AgentEvent::LoopEnd => {}
            AgentEvent::StepProgress { step, max_steps } => { self.chat.step = step; self.chat.max_steps = max_steps; }
            AgentEvent::PhaseChanged { phase } => {
                match phase {
                    Phase::PreparingStep => self.phase = AppPhase::Thinking,
                    Phase::StreamingModel => self.phase = AppPhase::Streaming,
                    Phase::ExecutingTools => self.phase = AppPhase::ExecutingTools,
                    _ => {}
                }
            }
            // 权限审批必须强制跳底：不跳用户看不到审批提示，
            // 对话会卡在 WaitingPermission 无法继续
            AgentEvent::PermissionRequired { tool_name, args, message, suggestions, .. } => {
                self.phase = AppPhase::WaitingPermission;
                self.agent.pending_approval = None;
                self.agent.pending_permission_ctx = Some(super::PendingPermissionCtx {
                    tool_name,
                    args,
                    message: message.clone(),
                    suggestions,
                });
                self.chat.push_entry(ChatEntry::SystemInfo { text: format!("🔑 {}", message) });
                self.scroll.auto_follow = true;
            }
            AgentEvent::Usage { input_tokens, output_tokens, context_used, context_max, compact, by_source } => {
                self.env.total_input_tokens += input_tokens as u64;
                self.env.total_output_tokens += output_tokens as u64;
                self.env.context_used = context_used;
                self.env.context_max = context_max;
                self.env.compact = compact;
                self.env.by_source = by_source;
            }
            AgentEvent::SystemNotice { text } => {
                // 系统提示（后台任务完成等）即时显示。流式缓冲非空时不 finalize——
                // 通知插在消息流中间即可，回复继续在缓冲里流（否则被切成两段）
                if self.chat.streaming_text.is_empty() && self.chat.streaming_thinking.is_empty() {
                    self.chat.finalize_streaming();
                }
                self.chat.push_entry(ChatEntry::SystemInfo { text: format!("ℹ {text}") });
            }
            // 计划更新：存下全量计划，输入框上方渲染进度行（不进消息流）
            AgentEvent::PlanUpdated { plan } => {
                self.plan = Some(plan);
            }
            // 提问（ask_user）：进入浮层态逐题选择（↑↓ 移动、Enter 确认、Esc 放弃）
            AgentEvent::UserQuestionRequired { questions } => {
                self.phase = AppPhase::WaitingQuestion;
                self.agent.pending_question = Some(super::agent_comm::PendingQuestionCtx {
                    questions,
                    current: 0,
                    answers: Vec::new(),
                    cursor: 0,
                });
                self.scroll.auto_follow = true;
            }
            AgentEvent::RunSettled => {
                self.chat.finalize_streaming();
                self.phase = AppPhase::Idle;
                self.agent.rx = None;
                self.agent.cancel_started = None;
            }
            AgentEvent::Error { message } => {
                self.chat.finalize_streaming();
                self.chat.push_entry(ChatEntry::Error { text: message });
                self.phase = AppPhase::Idle;
                self.agent.rx = None;
                self.agent.cancel_started = None;
            }
        }
    }

    pub async fn send_pending_message(&mut self) {
        let Some(text) = self.agent.pending_message.take() else { return };
        // 用户主动发送自己的消息：跟随到自己的消息（区别于"新内容被动到达"）
        self.scroll.auto_follow = true;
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
        let ide_context = crate::ide_context::fetch_ide_context(&self.env.working_dir.to_string_lossy()).await;
        if let Some(ide) = &ide_context {
            use wem_protocol::injection::ContextFragment as _;
            let _ = self.agent.client.update_context(
                &self.agent.session_id,
                &wem_protocol::session::UserContext { ide_context: Some(ide.render()) },
            ).await;
        }
        // 唯一 request_id：daemon 按它做幂等去重（重发同 id 幂等重试），
        // 每条消息必须换新 id——复用常量会让第二条消息起全部被判重复拒绝
        self.agent.request_seq += 1;
        let request_id = format!("cli-{}", self.agent.request_seq);
        match self.agent.client.start_chat(&self.agent.session_id, &text, &request_id, attachments).await {
            // 忙时投递（服务端入队）会返回新订阅——保留现有接收端不换：
            // 换新订阅会丢掉替换瞬间还在管道里的事件（视觉上少几帧流式）
            Ok(rx) => {
                if self.agent.rx.is_none() {
                    self.agent.rx = Some(rx);
                }
            }
            Err(e) => {
                self.chat.push_entry(ChatEntry::Error { text: format!("Failed to start chat: {}", e) });
                self.phase = AppPhase::Idle;
            }
        }
    }

    pub async fn send_pending_approval(&mut self) {
        let Some(decision) = self.agent.pending_approval.take() else { return };
        let label = match &decision {
            ApprovalDecision::AllowOnce => "✓ 已允许".to_string(),
            ApprovalDecision::AllowAlways { .. } => "✓ 已允许（始终）".to_string(),
            ApprovalDecision::Deny => "✗ 已拒绝".to_string(),
            ApprovalDecision::DenyAlways { .. } => "✗ 已拒绝（始终）".to_string(),
        };
        self.agent.pending_permission_ctx = None;
        self.phase = AppPhase::ExecutingTools;
        match self.agent.client.resolve_permission(&self.agent.session_id, &decision).await {
            Ok(()) => self.chat.push_entry(ChatEntry::SystemInfo { text: label }),
            Err(e) => self.chat.push_entry(ChatEntry::Error { text: format!("审批失败：{}", e) }),
        }
    }

    /// 发送提问的回答（tick 消费 pending_question_answer）
    pub async fn send_pending_question(&mut self) {
        use super::agent_comm::QuestionAnswer;
        let Some(answer) = self.agent.pending_question_answer.take() else { return };
        self.agent.pending_question = None;
        self.phase = AppPhase::ExecutingTools;
        let (answers, label) = match &answer {
            QuestionAnswer::Picked(a) => (Some(a.clone()), format!("✓ 已回答（{} 问）", a.len())),
            QuestionAnswer::Dismissed => (None, "（跳过提问）".to_string()),
        };
        match self.agent.client.resolve_question(&self.agent.session_id, answers).await {
            Ok(()) => self.chat.push_entry(ChatEntry::SystemInfo { text: label }),
            Err(e) => self.chat.push_entry(ChatEntry::Error { text: format!("回答失败：{}", e) }),
        }
    }

    pub async fn apply_pending_model(&mut self) {
        let Some(model) = self.agent.pending_model.take() else { return };
        match self.agent.client.set_session_model(&self.agent.session_id, &model).await {
            Ok(()) => {
                self.env.model = model.clone();
                self.chat.push_entry(ChatEntry::SystemInfo { text: format!("✓ 模型切换 → {}", model) });
            }
            Err(e) => self.chat.push_entry(ChatEntry::Error { text: e }),
        }
    }
}
