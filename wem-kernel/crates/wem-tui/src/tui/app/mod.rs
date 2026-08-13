//! App — TUI 应用状态机（子模块入口）
//!
//! App struct 按职责拆分为子 struct，通过组合持有。跨域编排方法留在 impl App。

pub mod input;
pub mod chat;
pub mod scroll;
pub mod agent_comm;
pub mod session_picker;
pub mod env;

// Re-export
pub use input::InputState;
pub use chat::{ChatState, ChatEntry, ToolCallStatus, format_args_json};
pub use scroll::ScrollState;
pub use agent_comm::{AgentComm, PendingPermissionCtx};
pub use session_picker::SessionPicker;
pub use env::EnvInfo;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::broadcast;

use wem_core::agent::permission::ApprovalDecision;
use wem_core::agent::provider::{ContentBlock, Message, Role};
use wem_core::agent::session::AgentEvent;

use crate::tui::docs::{DocsMode, DocsState};

// ─── 常量/枚举/辅助 ─────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppView { Chat, Docs }

pub struct SlashCommand { pub name: &'static str, pub desc: &'static str }

pub const COMMANDS: &[SlashCommand] = &[
    SlashCommand { name: "/help", desc: "Show commands & keys" },
    SlashCommand { name: "/quit", desc: "Exit" },
    SlashCommand { name: "/exit", desc: "Exit" },
    SlashCommand { name: "/clear", desc: "Clear conversation" },
    SlashCommand { name: "/new", desc: "Start a new session" },
    SlashCommand { name: "/resume", desc: "Resume a session" },
    SlashCommand { name: "/model", desc: "Show current model" },
    SlashCommand { name: "/theme", desc: "Show / switch color theme" },
    SlashCommand { name: "/cost", desc: "Show token usage" },
    SlashCommand { name: "/stats", desc: "Show agent run stats" },
    SlashCommand { name: "/history", desc: "Show entry count" },
];

#[derive(Debug, Clone, PartialEq)]
pub enum AppPhase {
    Idle,
    Thinking,
    Streaming,
    ExecutingTools,
    WaitingPermission,
    Cancelling,
    PickingSession,
}

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub fn spinner_char(frame: u32) -> &'static str {
    SPINNER_FRAMES[frame as usize % SPINNER_FRAMES.len()]
}

pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 { format!("{:.1}M", n as f64 / 1_000_000.0) }
    else if n >= 1_000 { format!("{:.1}k", n as f64 / 1_000.0) }
    else { n.to_string() }
}

// ─── App ───────────────────────────────────────────────────

pub struct App {
    pub input: InputState,
    pub chat: ChatState,
    pub scroll: ScrollState,
    pub agent: AgentComm,
    pub picker: SessionPicker,
    pub env: EnvInfo,

    // 跨域
    pub view: AppView,
    pub docs: DocsState,
    pub phase: AppPhase,
    pub running: bool,
    pub tick_frame: u32,
    pub needs_redraw: bool,
    pub pending_docs_key: Option<KeyEvent>,
    pub pending_docs_refresh: bool,
    pub docs_cursor: Option<(u16, u16)>,
}

impl App {
    pub async fn new(client: Arc<dyn crate::tui::daemon_api::DaemonApi>, model: String) -> Self {
        let opts = crate::tui::daemon_api::CreateSessionOpts {
            model: Some(model.clone()),
            ..Default::default()
        };
        let session_id = client.create_session(Some(opts)).await.unwrap_or_default();
        let models = client.list_models().await.unwrap_or_default();
        let working_dir = std::env::current_dir().unwrap_or_default();
        let (git_branch, git_dirty) = read_git_status(&working_dir);
        let docs = client.list_documents().await.unwrap_or_default();

        Self {
            input: InputState::new(),
            chat: ChatState::new(),
            scroll: ScrollState::new(),
            agent: AgentComm::new(client, models, session_id),
            picker: SessionPicker::new(),
            env: EnvInfo::new(model, working_dir, git_branch, git_dirty),
            view: AppView::Chat,
            docs: DocsState::new(docs),
            phase: AppPhase::Idle,
            running: true,
            tick_frame: 0,
            needs_redraw: true,
            pending_docs_key: None,
            pending_docs_refresh: false,
            docs_cursor: None,
        }
    }

    // ── 键盘 ──

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.handle_ctrl_c();
            return true;
        }
        if self.view == AppView::Docs {
            self.pending_docs_key = Some(key);
            return true;
        }
        if self.phase == AppPhase::PickingSession {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.picker.resume_selected = self.picker.resume_selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.picker.resume_selected + 1 < self.picker.resume_items.len() {
                        self.picker.resume_selected += 1;
                    }
                }
                KeyCode::Enter => {
                    if let Some(item) = self.picker.resume_items.get(self.picker.resume_selected) {
                        self.picker.pending_resume = Some(item.id.clone());
                    }
                }
                KeyCode::Esc => self.phase = AppPhase::Idle,
                _ => {}
            }
            return true;
        }
        if self.phase == AppPhase::WaitingPermission {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter => self.agent.pending_approval = Some(ApprovalDecision::AllowOnce),
                KeyCode::Char('a') => {
                    let dec = self.agent.pending_permission_ctx.as_ref().and_then(|c| c.allow_rule())
                        .map(|rule| ApprovalDecision::AllowAlways { rule })
                        .unwrap_or(ApprovalDecision::AllowOnce);
                    self.agent.pending_approval = Some(dec);
                }
                KeyCode::Char('n') | KeyCode::Esc => self.agent.pending_approval = Some(ApprovalDecision::Deny),
                _ => {}
            }
            return true;
        }

        match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => self.input.insert_newline(),
            KeyCode::Enter => self.submit_input(),
            KeyCode::Char(c) => self.input.insert_char(c),
            KeyCode::Tab if self.phase == AppPhase::Idle && self.input.text.starts_with('/') => self.complete_command(),
            KeyCode::Tab if self.phase == AppPhase::Idle && !self.input.text.starts_with('/') => {
                self.pending_docs_refresh = true;
                self.docs.status.clear();
                self.docs.new_title_active = false;
                self.docs.mode = DocsMode::Browse;
                self.view = AppView::Docs;
            }
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Left => self.input.move_left(),
            KeyCode::Right => self.input.move_right(),
            KeyCode::Home => self.input.move_home(),
            KeyCode::End => self.input.move_end(),
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll.scroll_up(1),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll.scroll_down(1),
            KeyCode::PageUp => self.scroll.scroll_up(10),
            KeyCode::PageDown => self.scroll.scroll_down(10),
            KeyCode::Up if self.phase == AppPhase::Idle => {
                if self.input.text.starts_with('/') { self.move_cmd_selection(true) } else { self.input.history_prev() }
            }
            KeyCode::Down if self.phase == AppPhase::Idle => {
                if self.input.text.starts_with('/') { self.move_cmd_selection(false) } else { self.input.history_next() }
            }
            _ => {}
        }
        true
    }

    fn handle_ctrl_c(&mut self) {
        if self.scroll.selection.has_selection() {
            self.scroll.pending_copy = true;
            return;
        }
        match self.phase {
            AppPhase::Idle => self.running = false,
            AppPhase::PickingSession => self.phase = AppPhase::Idle,
            AppPhase::Cancelling => {
                self.phase = AppPhase::Idle;
                self.agent.rx = None;
                self.agent.cancel_started = None;
            }
            _ => {
                let client = self.agent.client.clone();
                let sid = self.agent.session_id.clone();
                tokio::spawn(async move { let _ = client.abort_session(&sid).await; });
                self.chat.finalize_streaming();
                self.chat.entries.push(ChatEntry::SystemInfo { text: "(cancelled)".into() });
                self.phase = AppPhase::Cancelling;
                self.agent.cancel_started = Some(Instant::now());
            }
        }
    }

    fn submit_input(&mut self) {
        let text = self.input.text.trim().to_string();
        if text.is_empty() { return; }
        if text.starts_with('/') {
            if text == "/" {
                self.chat.entries.push(ChatEntry::SystemInfo { text: "输入命令名，或按 Tab 补全（/help 查看全部）".into() });
                return;
            }
            self.handle_slash_command(&text);
            self.input.clear();
            return;
        }
        if self.phase != AppPhase::Idle { return; }

        self.chat.entries.push(ChatEntry::UserMessage { text: text.clone() });
        self.input.history.push(text.clone());
        self.input.history_index = 0;
        self.input.text.clear();
        self.input.cursor = 0;

        self.phase = AppPhase::Thinking;
        self.chat.streaming_text.clear();
        self.chat.streaming_thinking.clear();
        self.scroll.auto_follow = true;
        self.agent.pending_message = Some(text);
    }

    // ── 滚轮（跨 scroll + docs）──

    pub fn wheel_scroll(&mut self, up: bool) {
        if self.view == AppView::Docs {
            let delta = 3usize;
            if self.docs.mode == DocsMode::Edit {
                if up { self.docs.block_scroll = self.docs.block_scroll.saturating_sub(delta); }
                else { self.docs.block_scroll = self.docs.block_scroll.saturating_add(delta); }
                return;
            }
            if !self.docs.status.is_empty() {
                if up { self.docs.list_scroll = self.docs.list_scroll.saturating_sub(delta); }
                else { self.docs.list_scroll = self.docs.list_scroll.saturating_add(delta); }
            } else {
                let n = self.docs.children_docs().len();
                if up { self.docs.selected = self.docs.selected.saturating_sub(delta); }
                else if n > 0 { self.docs.selected = (self.docs.selected + delta).min(n - 1); }
            }
            return;
        }
        const WHEEL_LINES: usize = 3;
        if up { self.scroll.scroll_up(WHEEL_LINES); } else { self.scroll.scroll_down(WHEEL_LINES); }
    }

    // ── 选区代理 ──

    pub fn selection_start(&mut self, col: u16, row: u16) { self.scroll.selection_start(col, row); }
    pub fn selection_update(&mut self, col: u16, row: u16) { self.scroll.selection_update(col, row); }
    pub fn selection_finish(&mut self) { self.scroll.selection_finish(); }

    // ── 点击代理 ──

    pub fn handle_thinking_click(&mut self, row: u16) {
        if self.chat.toggle_thinking_at_row(row) { self.needs_redraw = true; }
    }
    pub fn handle_tool_click(&mut self, row: u16) {
        if self.chat.toggle_tool_at_row(row) { self.needs_redraw = true; }
    }

    // ── async 操作（tick 消耗 pending）──

    pub async fn send_pending_message(&mut self) {
        let Some(text) = self.agent.pending_message.take() else { return };
        use wem_core::agent::context_fragment::ContextFragment;
        let mut parts: Vec<String> = Vec::new();
        if let Some(ctx) = crate::tui::ide_context::fetch_ide_context(&self.env.working_dir.to_string_lossy()).await {
            parts.push(ctx.render());
        }
        parts.push(wem_core::agent::context_fragment::SimpleFragment::new("permissions", format!("mode: {}", crate::tui::ui::theme::mode_label(self.agent.permission_mode))).render());
        let mut env_str = format!("working_dir: {}\n", self.env.working_dir.display());
        if let Some(branch) = &self.env.git_branch {
            env_str.push_str(&format!("git_branch: {branch}"));
            if self.env.git_dirty > 0 { env_str.push_str(&format!(" ({} uncommitted)", self.env.git_dirty)); }
            env_str.push('\n');
        }
        parts.push(wem_core::agent::context_fragment::SimpleFragment::new("environment", env_str).render());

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

    pub(crate) async fn open_session_picker(&mut self) {
        self.picker.resume_items = self.agent.client.list_session_summaries().await.unwrap_or_default();
        self.picker.resume_selected = 0;
        if self.picker.resume_items.is_empty() {
            self.chat.entries.push(ChatEntry::SystemInfo { text: "没有可恢复的会话".into() });
        } else {
            self.phase = AppPhase::PickingSession;
        }
    }

    pub async fn apply_pending_resume(&mut self) {
        let Some(id) = self.picker.pending_resume.take() else { return };
        let (messages, mode) = match self.agent.client.get_session(&id).await {
            Ok(v) => v,
            Err(e) => {
                self.chat.entries.push(ChatEntry::Error { text: format!("会话不存在: {e}") });
                self.phase = AppPhase::Idle;
                return;
            }
        };
        let entries = rebuild_entries(&messages);
        self.agent.session_id = id;
        self.chat.entries = entries;
        self.agent.permission_mode = mode;
        self.chat.streaming_text.clear();
        self.chat.streaming_thinking.clear();
        self.agent.rx = None;
        self.input.clear();
        self.scroll.offset = 0;
        self.scroll.auto_follow = true;
        self.phase = AppPhase::Idle;
        self.chat.entries.push(ChatEntry::SystemInfo { text: "✓ 会话已恢复".into() });
    }

    pub async fn create_new_session(&mut self) {
        let opts = crate::tui::daemon_api::CreateSessionOpts {
            model: Some(self.env.model.clone()),
            ..Default::default()
        };
        match self.agent.client.create_session(Some(opts)).await {
            Ok(new_id) => self.picker.pending_resume = Some(new_id),
            Err(e) => self.chat.entries.push(ChatEntry::Error { text: format!("创建会话失败: {e}") }),
        }
    }

    pub async fn show_stats(&mut self) {
        match self.agent.client.stats().await {
            Ok(s) => {
                let mut lines = vec![
                    format!("轮数 {} · 完成 {} · 出错 {} · 取消 {}", s.total_turns, s.completed, s.errors, s.cancelled),
                    format!("Tokens — in {} · out {}", s.total_tokens_in, s.total_tokens_out),
                ];
                if !s.tools.is_empty() {
                    lines.push("工具调用:".to_string());
                    for (name, calls, errors) in &s.tools {
                        let err = if *errors > 0 { format!("（{} 失败）", errors) } else { String::new() };
                        lines.push(format!("  {name} × {calls} {err}"));
                    }
                }
                self.chat.entries.push(ChatEntry::SystemInfo { text: lines.join("\n") });
            }
            Err(e) => self.chat.entries.push(ChatEntry::Error { text: format!("stats 失败: {e}") }),
        }
    }

    pub async fn refresh_git(&mut self) {
        let dir = self.env.working_dir.clone();
        let (branch, dirty) = tokio::task::spawn_blocking(move || read_git_status(&dir)).await.unwrap_or((None, 0));
        self.env.git_branch = branch;
        self.env.git_dirty = dirty;
    }

    // ── agent event 轮询 ──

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
                use wem_core::agent::session::Phase;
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
                self.agent.pending_permission_ctx = Some(PendingPermissionCtx { message: message.clone(), suggestions });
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
}

// ─── 会话恢复辅助 ──────────────────────────────────────────

fn rebuild_entries(messages: &[Message]) -> Vec<ChatEntry> {
    let mut entries = Vec::new();
    let mut tool_index: HashMap<String, usize> = HashMap::new();
    for msg in messages {
        match msg.role {
            Role::System => {}
            Role::User => {
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => {
                            if text.starts_with("[Summary of earlier conversation:") {
                                entries.push(ChatEntry::SystemInfo { text: text.clone() });
                            } else {
                                entries.push(ChatEntry::UserMessage { text: text.clone() });
                            }
                        }
                        ContentBlock::ToolResult { tool_use_id, content, is_error } => {
                            if let Some(&idx) = tool_index.get(tool_use_id) {
                                if let ChatEntry::ToolCard { status, result, .. } = &mut entries[idx] {
                                    *status = if *is_error { ToolCallStatus::Error } else { ToolCallStatus::Done };
                                    *result = Some(content.clone());
                                }
                            }
                        }
                        ContentBlock::ToolUse { .. } => {}
                    }
                }
            }
            Role::Assistant => {
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => {
                            if !text.trim().is_empty() {
                                entries.push(ChatEntry::AssistantText { text: text.clone(), thinking: None, parsed: std::cell::OnceCell::new() });
                            }
                        }
                        ContentBlock::ToolUse { id, name, input } => {
                            tool_index.insert(id.clone(), entries.len());
                            entries.push(ChatEntry::ToolCard { id: id.clone(), name: name.clone(), args_summary: summarize_args(input), status: ToolCallStatus::Running, result: None });
                        }
                        ContentBlock::ToolResult { .. } => {}
                    }
                }
            }
        }
    }
    entries
}

fn summarize_args(input: &serde_json::Value) -> String {
    if let Some(obj) = input.as_object() {
        for key in &["command", "path", "file_path", "query", "pattern", "url"] {
            if let Some(v) = obj.get(*key).and_then(|v| v.as_str()) {
                return truncate_display(v, 60);
            }
        }
    }
    truncate_display(&input.to_string(), 60)
}

fn truncate_display(s: &str, max: usize) -> String {
    if s.chars().count() <= max { return s.to_string(); }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

fn read_git_status(dir: &std::path::Path) -> (Option<String>, u32) {
    use std::process::Command;
    let out = match Command::new("git").args(["status", "-b", "--porcelain"]).current_dir(dir).output() {
        Ok(o) if o.status.success() => o,
        _ => return (None, 0),
    };
    let s = String::from_utf8_lossy(&out.stdout);
    let mut lines = s.lines();
    let branch = lines.next().and_then(|h| {
        h.strip_prefix("## ").map(|r| {
            let name = r.split("...").next().unwrap_or(r);
            name.split_whitespace().next().unwrap_or(name).to_string()
        })
    });
    let dirty = lines.filter(|l| !l.is_empty()).count() as u32;
    (branch, dirty)
}
