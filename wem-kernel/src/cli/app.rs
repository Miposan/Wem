//! App — TUI 应用状态机
//!
//! 使用标准 session 模式，workspace 记忆通过 prompt 自动注入。

use std::collections::HashMap;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::broadcast;

use crate::agent::permission::{ApprovalDecision, Behavior, PermissionMode, RuleUpdate, RuleValue};
use crate::agent::provider::{ContentBlock, Message, Role};
use crate::agent::runtime::AgentRuntime;
use crate::agent::session::{AgentEvent, Phase, SessionConfig, SessionSummary};
use crate::cli::ui::pet::PetState;
use crate::cli::ui::pet::sprite::CatColorMap;

// ─── 对话条目 ──────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum ChatEntry {
    UserMessage { text: String },
    AssistantText { text: String },
    ToolCard {
        id: String,
        name: String,
        args_summary: String,
        status: ToolCallStatus,
        result: Option<String>,
    },
    SystemInfo { text: String },
    Error { text: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolCallStatus { Running, Done, Error }

// ─── 应用阶段 ──────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum AppPhase {
    Idle,
    Thinking,
    Streaming,
    ExecutingTools,
    WaitingPermission,
    PickingSession,   // /resume 会话选择浮层
}

impl AppPhase {
    pub fn label(&self) -> &str {
        match self {
            Self::Idle => "",
            Self::Thinking => "Thinking",
            Self::Streaming => "Responding",
            Self::ExecutingTools => "Running tools",
            Self::WaitingPermission => "Awaiting approval",
            Self::PickingSession => "Picking session",
        }
    }
}

// ─── 待审批上下文 ──────────────────────────────────────────────

/// 待审批的权限请求上下文（供 CLI 渲染 y/a/n 提示）
#[derive(Debug, Clone)]
pub struct PendingPermissionCtx {
    pub message: String,
    pub suggestions: Vec<RuleUpdate>,
}

impl PendingPermissionCtx {
    /// 提取"始终允许"的建议规则（首个 add_rules + allow）
    pub fn allow_rule(&self) -> Option<RuleValue> {
        for s in &self.suggestions {
            if let RuleUpdate::AddRules { behavior, rules, .. } = s {
                if *behavior == Behavior::Allow && !rules.is_empty() {
                    return Some(rules[0].clone());
                }
            }
        }
        None
    }
}

// ─── Spinner ───────────────────────────────────────────────

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner_char(frame: u32) -> &'static str {
    SPINNER_FRAMES[frame as usize % SPINNER_FRAMES.len()]
}

/// 权限模式可读标签（切换时落入聊天日志，告知用户当前模式语义）
pub fn mode_label(m: PermissionMode) -> &'static str {
    match m {
        PermissionMode::Default => "权限模式 → default（每个写操作/Bash 都确认）",
        PermissionMode::AcceptEdits => "权限模式 → accept-edits（⏵⏵ 工作区内编辑自动批准，Bash 仍确认）",
        PermissionMode::Bypass => "权限模式 → bypass（⏵⏵⏵ 跳过所有确认，deny/危险路径仍拦）",
    }
}

// ─── App ───────────────────────────────────────────────────

pub struct App {
    pub model: String,
    pub entries: Vec<ChatEntry>,
    pub phase: AppPhase,
    pub streaming_text: String,
    pub tick_frame: u32,
    pub step: u32,
    pub max_steps: u32,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,

    // Input
    pub input: String,
    pub cursor: usize,
    pub input_history: Vec<String>,
    pub history_index: usize,

    // Scroll
    pub scroll_offset: u16,
    pub auto_scroll: bool,

    // Agent
    pub runtime: Arc<AgentRuntime>,
    pub session_id: String,
    agent_rx: Option<broadcast::Receiver<AgentEvent>>,

    pub running: bool,
    pub pending_message: Option<String>,
    pub pending_approval: Option<ApprovalDecision>,
    pub pending_permission_ctx: Option<PendingPermissionCtx>,
    pub permission_mode: PermissionMode,
    pub pending_mode_change: Option<PermissionMode>,

    // /resume 会话选择
    pub resume_items: Vec<SessionSummary>,
    pub resume_selected: usize,
    pub pending_resume: Option<String>,

    pub pet: PetState,
}

impl App {
    pub async fn new(runtime: Arc<AgentRuntime>, model: String) -> Self {
        // 初始化 workspace
        if let Some(db) = runtime.db() {
            let _ = crate::block_system::service::wem::ensure_workspace(db);
        }

        // 创建默认 session
        let mut config = SessionConfig::default();
        config.model = model.clone();
        let session_id = runtime.create_session(config);

        // 查询初始权限模式（引擎从 .wem/permissions.json 加载，可能非 default）
        let permission_mode = runtime.permission_mode(&session_id).await.unwrap_or_default();

        Self {
            model,
            entries: Vec::new(),
            phase: AppPhase::Idle,
            streaming_text: String::new(),
            tick_frame: 0,
            step: 0, max_steps: 0,
            total_input_tokens: 0, total_output_tokens: 0,
            input: String::new(),
            cursor: 0,
            input_history: Vec::new(),
            history_index: 0,
            scroll_offset: 0,
            auto_scroll: true,
            runtime,
            session_id,
            agent_rx: None,
            running: true,
            pending_message: None,
            pending_approval: None,
            pending_permission_ctx: None,
            permission_mode,
            pending_mode_change: None,
            resume_items: Vec::new(),
            resume_selected: 0,
            pending_resume: None,
            pet: PetState::new(),
        }
    }

    fn byte_pos(&self, char_idx: usize) -> usize {
        self.input.char_indices().nth(char_idx).map(|(i, _)| i).unwrap_or(self.input.len())
    }

    fn char_count(&self) -> usize {
        self.input.chars().count()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        // Ctrl+C 始终生效（中止当前请求 / 退出）
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.handle_ctrl_c();
            return true;
        }

        // Shift+Tab：循环切换权限模式（default → acceptEdits → bypass → default）
        if key.code == KeyCode::BackTab {
            self.cycle_permission_mode();
            return true;
        }

        // 会话选择浮层：↑↓/jk 导航、Enter 恢复、Esc 取消
        if self.phase == AppPhase::PickingSession {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.resume_selected = self.resume_selected.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.resume_selected + 1 < self.resume_items.len() {
                        self.resume_selected += 1;
                    }
                }
                KeyCode::Enter => {
                    if let Some(item) = self.resume_items.get(self.resume_selected) {
                        self.pending_resume = Some(item.id.clone());
                    }
                }
                KeyCode::Esc => self.phase = AppPhase::Idle,
                _ => {}
            }
            return true;
        }

        // 审批模式：拦截 y/a/n，忽略其余按键（防止误输入污染输入缓冲）
        if self.phase == AppPhase::WaitingPermission && self.pending_approval.is_none() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    self.pending_approval = Some(ApprovalDecision::AllowOnce);
                }
                KeyCode::Char('a') => {
                    let dec = match self.pending_permission_ctx.as_ref().and_then(|c| c.allow_rule()) {
                        Some(rule) => ApprovalDecision::AllowAlways { rule },
                        None => ApprovalDecision::AllowOnce,
                    };
                    self.pending_approval = Some(dec);
                }
                KeyCode::Char('n') | KeyCode::Esc => {
                    self.pending_approval = Some(ApprovalDecision::Deny);
                }
                _ => {}
            }
            return true;
        }

        match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.input.insert(self.byte_pos(self.cursor), '\n');
                self.cursor += 1;
            }
            KeyCode::Enter => self.submit_input(),
            KeyCode::Char(c) => { self.input.insert(self.byte_pos(self.cursor), c); self.cursor += 1; }
            KeyCode::Backspace => self.handle_backspace(),
            KeyCode::Delete => self.handle_delete(),
            KeyCode::Left => { if self.cursor > 0 { self.cursor -= 1; } }
            KeyCode::Right => { if self.cursor < self.char_count() { self.cursor += 1; } }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.char_count(),
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll_up(1),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(10),
            KeyCode::PageDown => self.scroll_down(10),
            KeyCode::Up if self.phase == AppPhase::Idle => self.history_prev(),
            KeyCode::Down if self.phase == AppPhase::Idle => self.history_next(),
            _ => {}
        }
        true
    }

    fn handle_ctrl_c(&mut self) {
        if self.phase != AppPhase::Idle {
            self.runtime.abort_session(&self.session_id);
            self.finalize_streaming();
            self.phase = AppPhase::Idle;
            self.agent_rx = None;
            self.entries.push(ChatEntry::SystemInfo { text: "(cancelled)".into() });
        } else {
            self.running = false;
        }
    }

    /// Shift+Tab 循环切换权限模式（对标 Claude Code）。
    /// 仅设置 pending，由 tick 循环异步执行（需调 runtime）。
    fn cycle_permission_mode(&mut self) {
        if self.pending_mode_change.is_some() {
            return; // 上一轮切换尚在执行
        }
        let next = match self.permission_mode {
            PermissionMode::Default => PermissionMode::AcceptEdits,
            PermissionMode::AcceptEdits => PermissionMode::Bypass,
            PermissionMode::Bypass => PermissionMode::Default,
        };
        self.pending_mode_change = Some(next);
    }

    fn handle_backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.input.remove(self.byte_pos(self.cursor));
        }
    }

    fn handle_delete(&mut self) {
        if self.cursor < self.char_count() {
            self.input.remove(self.byte_pos(self.cursor));
        }
    }

    fn scroll_up(&mut self, lines: u16) {
        self.scroll_offset = self.scroll_offset.saturating_add(lines);
        self.auto_scroll = false;
    }

    fn scroll_down(&mut self, lines: u16) {
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
        if self.scroll_offset == 0 { self.auto_scroll = true; }
    }

    fn history_prev(&mut self) {
        if self.input_history.is_empty() { return; }
        if self.history_index < self.input_history.len() { self.history_index += 1; }
        let idx = self.input_history.len().saturating_sub(self.history_index);
        self.input = self.input_history[idx].clone();
        self.cursor = self.char_count();
    }

    fn history_next(&mut self) {
        if self.history_index > 1 {
            self.history_index -= 1;
            let idx = self.input_history.len().saturating_sub(self.history_index);
            self.input = self.input_history[idx].clone();
            self.cursor = self.char_count();
        } else {
            self.history_index = 0;
            self.input.clear();
            self.cursor = 0;
        }
    }

    fn submit_input(&mut self) {
        let text = self.input.trim().to_string();
        if text.is_empty() { return; }
        if text.starts_with('/') {
            self.handle_slash_command(&text);
            self.input.clear(); self.cursor = 0; self.history_index = 0;
            return;
        }
        if self.phase != AppPhase::Idle { return; }

        self.entries.push(ChatEntry::UserMessage { text: text.clone() });
        self.input_history.push(text.clone());
        self.history_index = 0;
        self.input.clear(); self.cursor = 0;

        self.phase = AppPhase::Thinking;
        self.streaming_text.clear();
        self.auto_scroll = true;

        self.pending_message = Some(text);
    }

    pub async fn send_pending_message(&mut self) {
        let Some(text) = self.pending_message.take() else { return };
        match self.runtime.start_chat_stream(&self.session_id, text, None).await {
            Ok(rx) => self.agent_rx = Some(rx),
            Err(e) => {
                self.entries.push(ChatEntry::Error { text: format!("Failed to start chat: {}", e) });
                self.phase = AppPhase::Idle;
            }
        }
    }

    /// 发送用户审批决定（y/a/n 按键触发，由 tick 循环异步执行）
    pub async fn send_pending_approval(&mut self) {
        let Some(decision) = self.pending_approval.take() else { return };
        let label = match &decision {
            ApprovalDecision::AllowOnce => "✓ 已允许".to_string(),
            ApprovalDecision::AllowAlways { .. } => "✓ 已允许（始终）".to_string(),
            ApprovalDecision::Deny => "✗ 已拒绝".to_string(),
            ApprovalDecision::DenyAlways { .. } => "✗ 已拒绝（始终）".to_string(),
        };
        self.pending_permission_ctx = None;
        // 乐观过渡到执行态，审批后后端会发 PhaseChanged 校正
        self.phase = AppPhase::ExecutingTools;
        match self.runtime.resolve_permission(&self.session_id, decision).await {
            Ok(()) => self.entries.push(ChatEntry::SystemInfo { text: label }),
            Err(e) => self.entries.push(ChatEntry::Error {
                text: format!("审批失败：{}", e),
            }),
        }
    }

    /// 应用待执行的权限模式切换（Shift+Tab 触发，tick 循环异步执行）。
    pub async fn apply_pending_mode_change(&mut self) {
        let Some(mode) = self.pending_mode_change.take() else { return };
        match self.runtime.set_permission_mode(&self.session_id, mode).await {
            Ok(()) => {
                self.permission_mode = mode;
                self.entries.push(ChatEntry::SystemInfo {
                    text: mode_label(mode).to_string(),
                });
                self.auto_scroll = true;
            }
            Err(_) => {
                self.entries.push(ChatEntry::Error {
                    text: "切换权限模式失败".to_string(),
                });
            }
        }
    }

    /// 打开会话选择浮层（/resume）。加载历史摘要，进入 PickingSession。
    fn open_session_picker(&mut self) {
        self.resume_items = self.runtime.list_session_summaries();
        self.resume_selected = 0;
        if self.resume_items.is_empty() {
            self.entries.push(ChatEntry::SystemInfo { text: "没有可恢复的会话".into() });
        } else {
            self.phase = AppPhase::PickingSession;
        }
    }

    /// 恢复指定会话（Enter 触发，tick 异步执行）：
    /// 切换 session_id + 重建历史条目 + 同步权限模式 + 重置输入。
    /// /new 也复用此路径（新建空会话 → 空 entries）。
    pub async fn apply_pending_resume(&mut self) {
        let Some(id) = self.pending_resume.take() else { return };
        let Some(session) = self.runtime.get_session(&id) else {
            self.entries.push(ChatEntry::Error { text: "会话不存在".into() });
            self.phase = AppPhase::Idle;
            return;
        };
        let (entries, mode) = {
            let s = session.lock().await;
            let mode = s.permission.lock().await.mode();
            (rebuild_entries(&s.messages), mode)
        };
        self.session_id = id;
        self.entries = entries;
        self.permission_mode = mode;
        self.streaming_text.clear();
        self.agent_rx = None;
        self.input.clear();
        self.cursor = 0;
        self.scroll_offset = 0;
        self.auto_scroll = true;
        self.phase = AppPhase::Idle;
        self.entries.push(ChatEntry::SystemInfo { text: "✓ 会话已恢复".into() });
    }

    pub fn poll_agent_events(&mut self) {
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
        match event {
            AgentEvent::TextDelta { text } => {
                self.streaming_text.push_str(&text);
                self.phase = AppPhase::Streaming;
                self.auto_scroll = true;
            }
            AgentEvent::ToolCallBegin { id, name, args } => {
                let args_str = args.to_string();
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
            AgentEvent::Done => {
                self.finalize_streaming();
                self.phase = AppPhase::Idle;
                self.agent_rx = None;
            }
            AgentEvent::Error { message } => {
                self.finalize_streaming();
                self.entries.push(ChatEntry::Error { text: message });
                self.pet.startle();
                self.phase = AppPhase::Idle;
                self.agent_rx = None;
            }
        }
    }

    fn finalize_streaming(&mut self) {
        if !self.streaming_text.is_empty() {
            let text = std::mem::take(&mut self.streaming_text);
            self.entries.push(ChatEntry::AssistantText { text });
        }
    }

    fn handle_slash_command(&mut self, cmd: &str) {
        match cmd {
            "/quit" | "/exit" => self.running = false,
            "/help" => {
                let help = vec![
                    ("Commands:", ""),
                    ("/help", "Show this help"),
                    ("/quit, /exit", "Exit the application"),
                    ("/clear", "Clear conversation history"),
                    ("/resume", "Resume a previous session"),
                    ("/new", "Start a new session"),
                    ("/model", "Show current model name"),
                    ("/cost", "Show token usage statistics"),
                    ("/color [name]", "Cycle/set cat color theme"),
                    ("/pet", "Pet the cat"),
                    ("/feed", "Feed the cat"),
                    ("/history", "Show conversation entry count"),
                    ("", ""),
                    ("Keys:", ""),
                    ("Enter", "Send message"),
                    ("Shift+Enter", "Insert new line"),
                    ("Ctrl+C", "Cancel current reply / Exit when idle"),
                    ("Shift+Up/Down", "Scroll chat"),
                    ("Up/Down", "Navigate input history"),
                ];
                for (cmd, desc) in help {
                    if desc.is_empty() {
                        self.entries.push(ChatEntry::SystemInfo { text: cmd.to_string() });
                    } else {
                        self.entries.push(ChatEntry::SystemInfo {
                            text: format!("  {:<20} {}", cmd, desc),
                        });
                    }
                }
            }
            "/clear" => {
                self.entries.clear();
                self.entries.push(ChatEntry::SystemInfo { text: "Conversation cleared.".into() });
            }
            "/resume" => {
                self.open_session_picker();
            }
            "/new" => {
                let mut config = SessionConfig::default();
                config.model = self.model.clone();
                let new_id = self.runtime.create_session(config);
                self.pending_resume = Some(new_id);
            }
            "/model" => {
                self.entries.push(ChatEntry::SystemInfo { text: format!("Model: {}", self.model) });
            }
            "/cost" => {
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("Tokens — input: {}, output: {}", self.total_input_tokens, self.total_output_tokens),
                });
            }
            cmd if cmd.starts_with("/color") || cmd.starts_with("/theme") => {
                let parts: Vec<&str> = cmd.split_whitespace().collect();
                if parts.len() > 1 {
                    let name = parts[1];
                    if let Some(idx) = CatColorMap::NAMES.iter().position(|&n| n == name) {
                        self.pet.set_color_map(CatColorMap::ALL[idx]);
                        self.entries.push(ChatEntry::SystemInfo {
                            text: format!("Cat color: {}", name),
                        });
                    } else {
                        self.entries.push(ChatEntry::Error {
                            text: format!("Unknown color: {}. Available: {}", name, CatColorMap::NAMES.join(", ")),
                        });
                    }
                } else {
                    let current = CatColorMap::ALL.iter().position(|t| *t == *self.pet.color_map()).unwrap_or(0);
                    let next = (current + 1) % CatColorMap::ALL.len();
                    self.pet.set_color_map(CatColorMap::ALL[next]);
                    self.entries.push(ChatEntry::SystemInfo {
                        text: format!("Cat color: {}", CatColorMap::NAMES[next]),
                    });
                }
            }
            "/pet" => {
                self.pet.pet();
                self.entries.push(ChatEntry::SystemInfo { text: "You pet the cat! purr~".into() });
            }
            "/feed" => {
                self.pet.feed();
                self.entries.push(ChatEntry::SystemInfo { text: "You fed the cat! yummy!".into() });
            }
            "/history" => {
                self.entries.push(ChatEntry::SystemInfo { text: format!("{} entries", self.entries.len()) });
            }
            _ => {
                self.entries.push(ChatEntry::Error { text: format!("Unknown command: {}", cmd) });
            }
        }
    }
}

// ─── 会话恢复辅助 ──────────────────────────────────────────

/// 从持久化的 Message 列表重建 ChatEntry（供 /resume 恢复历史对话显示）。
/// ToolUse 与后续 ToolResult 按 id 配对；无配对结果的 tool 卡片保持 Running。
fn rebuild_entries(messages: &[Message]) -> Vec<ChatEntry> {
    let mut entries = Vec::new();
    // tool_use_id → entries 索引（用于后续 ToolResult 回填状态/结果）
    let mut tool_index: HashMap<String, usize> = HashMap::new();
    for msg in messages {
        match msg.role {
            Role::System => {}
            Role::User => {
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => {
                            entries.push(ChatEntry::UserMessage { text: text.clone() });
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
                                entries.push(ChatEntry::AssistantText { text: text.clone() });
                            }
                        }
                        ContentBlock::ToolUse { id, name, input } => {
                            tool_index.insert(id.clone(), entries.len());
                            entries.push(ChatEntry::ToolCard {
                                id: id.clone(),
                                name: name.clone(),
                                args_summary: summarize_args(input),
                                status: ToolCallStatus::Running,
                                result: None,
                            });
                        }
                        ContentBlock::ToolResult { .. } => {}
                    }
                }
            }
        }
    }
    entries
}

/// 工具参数摘要：优先取 command/path 等关键字符串字段，否则整体 JSON 截断。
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

/// 按 char 数截断显示字符串（末尾加省略号）
fn truncate_display(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}
