//! Agent 事件处理（从 app.rs 拆出）
//!
//! 消费 broadcast 通道的 AgentEvent，更新 App 状态（流式文本、工具卡片、phase 等）。
//! 所有方法都是 `impl App` 的扩展。

use crate::tui::app::{App, AppPhase, ChatEntry, PendingPermissionCtx, ToolCallStatus};
use crate::tui::app::format_args_json;
use std::cell::OnceCell;
use std::time::Duration;
use tokio::sync::broadcast;
use wem_core::agent::session::{AgentEvent, Phase};

impl App {
    fn check_cancel_timeout(&mut self) {
        if self.phase == AppPhase::Cancelling {
            if let Some(started) = self.cancel_started {
                if started.elapsed() > Duration::from_secs(8) {
                    self.phase = AppPhase::Idle;
                    self.agent_rx = None;
                    self.cancel_started = None;
                }
            }
        }
    }

    pub(crate) fn poll_agent_events(&mut self) {
        self.check_cancel_timeout();
        let events: Vec<AgentEvent> = {
            let Some(rx) = &mut self.agent_rx else { return };
            let mut collected = Vec::new();
            loop {
                match rx.try_recv() {
                    Ok(event) => collected.push(event),
                    Err(broadcast::error::TryRecvError::Empty) => break,
                    Err(broadcast::error::TryRecvError::Closed) => { self.agent_rx = None; break; }
                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                }
            }
            collected
        };
        for event in events { self.handle_agent_event(event); }
    }

    fn handle_agent_event(&mut self, event: AgentEvent) {
        // Cancelling 阶段：只有 Done/Error 能收尾回 Idle，其余残留事件（broadcast 通道里
        // Ctrl+C 前的 TextDelta / ToolCallBegin / PhaseChanged）丢弃——否则会把 phase 覆盖
        // 回 Streaming/ExecutingTools，破坏 Cancelling 状态。
        if self.phase == AppPhase::Cancelling {
            match event {
                AgentEvent::Done => {
                    self.phase = AppPhase::Idle;
                    self.agent_rx = None;
                    self.cancel_started = None;
                }
                AgentEvent::Error { message } => {
                    self.entries.push(ChatEntry::Error { text: message });
                    self.phase = AppPhase::Idle;
                    self.agent_rx = None;
                    self.cancel_started = None;
                }
                _ => {} // 丢弃：Cancelling 期间忽略中间态事件
            }
            return;
        }
        match event {
            AgentEvent::TextDelta { text } => {
                self.streaming_text.push_str(&text);
                self.phase = AppPhase::Streaming;
                self.auto_scroll = true;
            }
            AgentEvent::Thinking { text } => {
                self.streaming_thinking.push_str(&text);
            }
            AgentEvent::ToolCallBegin { id, name, args } => {
                let args_str = format_args_json(&args);
                let summary = if args_str.len() > 80 {
                    format!("{}...", &args_str[..args_str.floor_char_boundary(80)])
                } else { args_str };
                self.finalize_streaming();
                self.entries.push(ChatEntry::ToolCard {
                    id, name, args_summary: summary,
                    status: ToolCallStatus::Running, result: None,
                });
                self.phase = AppPhase::ExecutingTools;
                self.auto_scroll = true;
            }
            AgentEvent::ToolCallEnd { id, result_summary } => {
                let is_error = result_summary.starts_with("Error:");
                for entry in self.entries.iter_mut().rev() {
                    if let ChatEntry::ToolCard { id: card_id, status, result, .. } = entry {
                        if card_id == &id {
                            *status = if is_error { ToolCallStatus::Error } else { ToolCallStatus::Done };
                            *result = Some(result_summary);
                            break;
                        }
                    }
                }
                self.auto_scroll = true;
            }
            AgentEvent::StepProgress { step, max_steps } => { self.step = step; self.max_steps = max_steps; }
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
                self.pending_approval = None;
                self.pending_permission_ctx = Some(PendingPermissionCtx {
                    message: message.clone(),
                    suggestions,
                });
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("🔑 {}", message),
                });
                self.auto_scroll = true;
            }
            AgentEvent::Usage { input_tokens, output_tokens, context_used, context_max } => {
                self.total_input_tokens += input_tokens as u64;
                self.total_output_tokens += output_tokens as u64;
                self.context_used = context_used;
                self.context_max = context_max;
            }
            AgentEvent::Done => {
                self.finalize_streaming();
                self.phase = AppPhase::Idle;
                self.agent_rx = None;
                self.cancel_started = None;
            }
            AgentEvent::Error { message } => {
                self.finalize_streaming();
                self.entries.push(ChatEntry::Error { text: message });
                self.phase = AppPhase::Idle;
                self.agent_rx = None;
                self.cancel_started = None;
            }
        }
    }

    pub(crate) fn finalize_streaming(&mut self) {
        let text = std::mem::take(&mut self.streaming_text);
        // thinking 归属到同一条 entry，并清空流式缓冲（避免残留显示在新 entry 下方）
        let thinking = if self.streaming_thinking.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.streaming_thinking))
        };
        if !text.is_empty() || thinking.is_some() {
            self.entries.push(ChatEntry::AssistantText { text, thinking, parsed: OnceCell::new() });
        }
    }

}
