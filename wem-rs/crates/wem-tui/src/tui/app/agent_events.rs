//! Agent 事件处理 + async 操作（impl App 扩展）
//!
//! 消费 broadcast 通道的 AgentEvent，更新对话状态；处理 pending 的异步操作。

use std::time::Duration;

use tokio::sync::broadcast;

use wem_core::agent::permission::ApprovalDecision;
use wem_core::agent::session::{AgentEvent, Phase};

use crate::tui::app::{App, AppPhase, ChatEntry, ToolCallStatus, format_args_json};

impl App {
    pub(crate) fn poll_agent_events(&mut self) {
        self.check_cancel_timeout();
        let events: Vec<AgentEvent> = {
            let Some(rx) = &mut self.agent.rx else { return };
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
        };
        for event in events { self.handle_agent_event(event); }
    }

    fn check_cancel_timeout(&mut self) {
        if self.phase == AppPhase::Cancelling {
            if let Some(started) = self.agent.cancel_started {
                if started.elapsed() > Duration::from_secs(8) {
                    self.phase = AppPhase::Idle;
                    self.agent.rx = None;
                    self.agent.cancel_started = None;
                }
            }
        }
    }

    fn handle_agent_event(&mut self, event: AgentEvent) {
        if self.phase == AppPhase::Cancelling {
            match event {
                AgentEvent::Done => { self.phase = AppPhase::Idle; self.agent.rx = None; self.agent.cancel_started = None; }
                AgentEvent::Error { message } => { self.chat.entries.push(ChatEntry::Error { text: message }); self.phase = AppPhase::Idle; self.agent.rx = None; self.agent.cancel_started = None; }
                _ => {}
            }
            return;
        }
        match event {
            AgentEvent::TextDelta { text } => { self.chat.streaming_text.push_str(&text); self.phase = AppPhase::Streaming; self.scroll.auto_follow = true; }
            AgentEvent::Thinking { text } => { self.chat.streaming_thinking.push_str(&text); }
            AgentEvent::ToolCallBegin { id, name, args } => {
                let args_str = format_args_json(&args);
                let summary = if args_str.len() > 80 { format!("{}...", &args_str[..args_str.floor_char_boundary(80)]) } else { args_str };
                self.chat.finalize_streaming();
                self.chat.entries.push(ChatEntry::ToolCard { id, name, args_summary: summary, status: ToolCallStatus::Running, result: None });
                self.phase = AppPhase::ExecutingTools;
                self.scroll.auto_follow = true;
            }
            AgentEvent::ToolCallEnd { id, result_summary } => {
                let is_error = result_summary.starts_with("Error:");
                for entry in self.chat.entries.iter_mut().rev() {
                    if let ChatEntry::ToolCard { id: card_id, status, result, .. } = entry {
                        if card_id == &id { *status = if is_error { ToolCallStatus::Error } else { ToolCallStatus::Done }; *result = Some(result_summary); break; }
                    }
                }
                self.scroll.auto_follow = true;
            }
            AgentEvent::StepProgress { step, max_steps } => { self.chat.step = step; self.chat.max_steps = max_steps; }
            AgentEvent::PhaseChanged { phase } => {
                match phase {
                    Phase::PreparingTurn => self.phase = AppPhase::Thinking,
                    Phase::StreamingModel => self.phase = AppPhase::Streaming,
                    Phase::ExecutingTools => self.phase = AppPhase::ExecutingTools,
                    _ => {}
                }
            }
            AgentEvent::PermissionRequired { message, suggestions, .. } => {
                self.phase = AppPhase::WaitingPermission;
                self.agent.pending_approval = None;
                self.agent.pending_permission_ctx = Some(super::PendingPermissionCtx { message: message.clone(), suggestions });
                self.chat.entries.push(ChatEntry::SystemInfo { text: format!("🔑 {}", message) });
                self.scroll.auto_follow = true;
            }
            AgentEvent::Usage { input_tokens, output_tokens, context_used, context_max } => {
                self.env.total_input_tokens += input_tokens as u64;
                self.env.total_output_tokens += output_tokens as u64;
                self.env.context_used = context_used;
                self.env.context_max = context_max;
            }
            AgentEvent::Done => { self.chat.finalize_streaming(); self.phase = AppPhase::Idle; self.agent.rx = None; self.agent.cancel_started = None; }
            AgentEvent::Error { message } => { self.chat.finalize_streaming(); self.chat.entries.push(ChatEntry::Error { text: message }); self.phase = AppPhase::Idle; self.agent.rx = None; self.agent.cancel_started = None; }
        }
    }

    pub async fn send_pending_message(&mut self) {
        let Some(text) = self.agent.pending_message.take() else { return };
        use wem_core::agent::injection::ContextFragment;
        let mut parts: Vec<String> = Vec::new();
        if let Some(ctx) = crate::tui::ide_context::fetch_ide_context(&self.env.working_dir.to_string_lossy()).await {
            parts.push(ctx.render());
        }
        parts.push(wem_core::agent::injection::SimpleFragment::new("permissions", format!("mode: {}", crate::tui::ui::theme::mode_label(self.agent.permission_mode))).render());
        let mut env_str = format!("working_dir: {}\n", self.env.working_dir.display());
        if let Some(branch) = &self.env.git_branch {
            env_str.push_str(&format!("git_branch: {branch}"));
            if self.env.git_dirty > 0 { env_str.push_str(&format!(" ({} uncommitted)", self.env.git_dirty)); }
            env_str.push('\n');
        }
        parts.push(wem_core::agent::injection::SimpleFragment::new("environment", env_str).render());

        let text = format!("{}\n\n{}", parts.join("\n\n"), text);
        match self.agent.client.start_chat(&self.agent.session_id, &text, "cli").await {
            Ok(rx) => self.agent.rx = Some(rx),
            Err(e) => {
                self.chat.entries.push(ChatEntry::Error { text: format!("Failed to start chat: {}", e) });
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
            Ok(()) => self.chat.entries.push(ChatEntry::SystemInfo { text: label }),
            Err(e) => self.chat.entries.push(ChatEntry::Error { text: format!("审批失败：{}", e) }),
        }
    }

    pub async fn apply_pending_model(&mut self) {
        let Some(model) = self.agent.pending_model.take() else { return };
        match self.agent.client.set_session_model(&self.agent.session_id, &model).await {
            Ok(()) => {
                self.env.model = model.clone();
                self.chat.entries.push(ChatEntry::SystemInfo { text: format!("✓ 模型切换 → {}", model) });
            }
            Err(e) => self.chat.entries.push(ChatEntry::Error { text: e }),
        }
    }
}
