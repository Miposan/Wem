//! App — TUI 应用状态机
//!
//! 使用标准 session 模式，workspace 记忆通过 prompt 自动注入。

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;
use tokio::sync::broadcast;

use wem_core::agent::permission::{ApprovalDecision, Behavior, PermissionMode, RuleUpdate, RuleValue};
use wem_core::agent::provider::{ContentBlock, Message, Role};
use wem_core::agent::runtime::AgentRuntime;
use wem_core::agent::session::{AgentEvent, Phase, SessionConfig, SessionSummary};
use wem_core::knowledge::storage::{DocumentStore, SqliteStore};

use crate::tui::docs::{DocsAction, DocsMode, DocsState};

// ─── 视图 ──────────────────────────────────────────────────

/// 主界面视图：对话 或 文档浏览
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppView {
    /// AI 对话（默认）
    Chat,
    /// 文档浏览：左栏文档树 + 右栏块树
    Docs,
}

// ─── 对话条目 ──────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum ChatEntry {
    UserMessage { text: String },
    AssistantText {
        text: String,
        /// 扩展思考（glm reasoning_content / Claude thinking）。完成后归属此 entry，
        /// 渲染在正文上方，默认折叠摘要。
        thinking: Option<String>,
        /// 缓存：宽度无关的 markdown 解析结果（resize 时只重排不重解析）
        #[allow(clippy::type_complexity)]
        parsed: OnceCell<Arc<crate::tui::ui::markdown::ParsedMarkdown>>,
    },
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

// ─── 斜杠命令注册表（/help 列表 + Tab 补全共用，单一信息源） ───

pub struct SlashCommand {
    pub name: &'static str,
    pub desc: &'static str,
}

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
    SlashCommand { name: "/history", desc: "Show entry count" },
];

// ─── 应用阶段 ──────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum AppPhase {
    Idle,
    Thinking,
    Streaming,
    ExecutingTools,
    WaitingPermission,
    /// 用户 Ctrl+C 取消后、等后端 AgentLoop 确认取消完成前的中间态：
    /// 阻止再次提交（否则后端 session 仍 Running → "Session is already running"）。
    Cancelling,
    PickingSession,   // /resume 会话选择浮层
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

/// JSON 参数 → "key: value, key: value"（工具卡片显示，非原始 JSON）
pub fn format_args_json(args: &serde_json::Value) -> String {
    if let Some(obj) = args.as_object() {
        obj.iter()
            .map(|(k, v)| format!("{}: {}", k, format_json_value(v)))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        args.to_string()
    }
}

fn format_json_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => "null".into(),
        other => other.to_string(),
    }
}

// ─── App ───────────────────────────────────────────────────

pub struct App {
    pub model: String,

    /// 当前主视图（对话 / 文档浏览）
    pub view: AppView,
    /// 文档浏览状态（view == Docs 时活跃）
    pub docs: DocsState,

    pub entries: Vec<ChatEntry>,
    pub phase: AppPhase,
    pub streaming_text: String,
    pub streaming_thinking: String,
    pub tick_frame: u32,
    pub step: u32,
    pub max_steps: u32,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub context_used: u32,           // 当前上下文 token（最近一次 API input）
    pub context_max: u32,            // 上下文窗口上限
    pub git_branch: Option<String>,  // 当前 git 分支（None = 非 git 仓库）
    pub git_dirty: u32,              // 未提交改动文件数
    pub working_dir: PathBuf,        // 会话工作目录（git 查询基准）

    // Input
    pub input: String,
    pub cursor: usize,
    pub input_history: Vec<String>,
    pub history_index: usize,
    pub cmd_selected: usize,   // / 命令补全候选选中索引

    // Scroll（usize：长对话视觉行数可能超 u16 上限）
    pub scroll_offset: usize,
    pub auto_scroll: bool,

    // 鼠标选区（自建选择，对标 Claude Code）
    pub selection: crate::tui::ui::selection::SelectionState,
    pub pending_copy: bool,
    pub copied_text: Option<String>,
    pub chat_area: ratatui::layout::Rect, // 聊天区矩形（render 每帧更新，供选区坐标映射）

    // Agent
    pub runtime: Arc<AgentRuntime>,
    pub store: Arc<SqliteStore>,  // 知识库主存储（文档视图直调，不走 HTTP）
    pub session_id: String,
    agent_rx: Option<broadcast::Receiver<AgentEvent>>,

    pub running: bool,
    pub pending_message: Option<String>,
    pub pending_approval: Option<ApprovalDecision>,
    pub pending_permission_ctx: Option<PendingPermissionCtx>,
    pub permission_mode: PermissionMode,
    /// 待切换的模型名（/model <name> 触发，tick 异步执行）
    pub pending_model: Option<String>,

    // /resume 会话选择
    pub resume_items: Vec<SessionSummary>,
    pub resume_selected: usize,
    pub pending_resume: Option<String>,

    /// 是否需要重绘（对标 CodeWhale needs_redraw：状态变更置 true，绘制后置 false）
    pub needs_redraw: bool,

    /// 已展开 thinking 的 AssistantText entry 索引集合（默认全折叠）
    pub thinking_expanded: HashSet<usize>,
    /// 本帧 thinking 折叠行在终端的 (row, entry_idx) —— 渲染时重建，供鼠标点击命中
    pub thinking_click_rows: Vec<(u16, usize)>,
    /// 已展开工具调用的 entry 索引集合（默认全折叠，对标 Claude Code）
    pub tool_expanded: HashSet<usize>,
    /// 本帧工具调用折叠行在终端的 (row, entry_idx) —— 渲染时重建，供鼠标点击命中
    pub tool_click_rows: Vec<(u16, usize)>,
    /// 鼠标左键按下时的终端 (col, row)—— Up 时据此判定"单击"（容差内）还是拖选
    pub mouse_down_terminal: Option<(u16, u16)>,
    /// Cancelling 阶段开始时刻：超时兜底（后端确认取消可能卡在 provider 请求）
    pub cancel_started: Option<Instant>,

    /// 文档视图光标屏幕坐标（draw 后 `set_cursor` 用；None = 不设置）。
    /// 真实终端光标让编辑"无感"（闪烁/跟随/输入法候选框定位）。
    pub docs_cursor: Option<(u16, u16)>,
    /// 本帧聊天视觉行缓存（渲染时更新）：选区文本提取的数据源。
    /// buffer 只含可见行，选区跨出窗口时需完整视觉行才能复制全部选中内容。
    pub chat_visual: Vec<Line<'static>>,
}

impl App {
    pub async fn new(runtime: Arc<AgentRuntime>, model: String, store: Arc<SqliteStore>) -> Self {
        // 创建默认 session
        let mut config = SessionConfig::default();
        config.model = model.clone();
        let working_dir = config.working_dir.clone();
        let session_id = runtime.create_session(config);

        // 查询初始权限模式（引擎从 .wem/permissions.json 加载，可能非 default）
        let permission_mode = runtime.permission_mode(&session_id).await.unwrap_or_default();

        // 初始 git 状态（分支 + 改动数）
        let (git_branch, git_dirty) = read_git_status(&working_dir);

        // 加载文档列表（文档视图初始数据）
        let docs = store.list_all_documents().unwrap_or_default();

        Self {
            model,
            view: AppView::Chat,
            docs: DocsState::new(docs),
            entries: Vec::new(),
            phase: AppPhase::Idle,
            streaming_text: String::new(),
            streaming_thinking: String::new(),
            tick_frame: 0,
            step: 0, max_steps: 0,
            total_input_tokens: 0, total_output_tokens: 0,
            context_used: 0, context_max: 0,
            git_branch, git_dirty,
            working_dir,
            input: String::new(),
            cursor: 0,
            input_history: Vec::new(),
            history_index: 0,
            cmd_selected: 0,
            scroll_offset: 0,
            auto_scroll: true,
            selection: Default::default(),
            pending_copy: false,
            copied_text: None,
            chat_area: ratatui::layout::Rect::default(),
            runtime,
            store,
            session_id,
            agent_rx: None,
            running: true,
            pending_message: None,
            pending_approval: None,
            pending_permission_ctx: None,
            permission_mode,
            pending_model: None,
            resume_items: Vec::new(),
            resume_selected: 0,
            pending_resume: None,
            needs_redraw: true,
            thinking_expanded: HashSet::new(),
            thinking_click_rows: Vec::new(),
            tool_expanded: HashSet::new(),
            tool_click_rows: Vec::new(),
            mouse_down_terminal: None,
            cancel_started: None,
            docs_cursor: None,
            chat_visual: Vec::new(),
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

        // 文档视图：委托给 docs 模块处理按键（编辑/导航/块操作全在 docs.rs）
        if self.view == AppView::Docs {
            if self.docs.handle_key(key, &self.store) == DocsAction::ExitView {
                self.view = AppView::Chat;
            }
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

        // 审批模式：所有按键都拦截（防止重复按键泄漏到输入缓冲）
        // pending_approval 已被设置时仍拦截，等 tick 异步消耗后 phase 会切换
        if self.phase == AppPhase::WaitingPermission {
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
            KeyCode::Tab if self.phase == AppPhase::Idle && self.input.starts_with('/') => {
                self.complete_command();
            }
            // 空闲且不是 /命令时，Tab 切到文档浏览视图（浏览态 = 文档列表，纯键盘操作）
            KeyCode::Tab if self.phase == AppPhase::Idle && !self.input.starts_with('/') => {
                self.docs.refresh(&self.store);
                self.docs.status.clear();
                self.docs.new_title_active = false;
                self.docs.mode = crate::tui::docs::DocsMode::Browse;
                self.view = AppView::Docs;
            }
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
            KeyCode::Up if self.phase == AppPhase::Idle => {
                if self.input.starts_with('/') { self.move_cmd_selection(true) } else { self.history_prev() }
            }
            KeyCode::Down if self.phase == AppPhase::Idle => {
                if self.input.starts_with('/') { self.move_cmd_selection(false) } else { self.history_next() }
            }
            _ => {}
        }
        true
    }

    fn handle_ctrl_c(&mut self) {
        // 有选区时 Ctrl+C 复制选区（对标终端习惯：选中 + Ctrl+C = 复制，不退出）
        // pending_copy 触发下帧 draw 提取文本 + OSC 52 写剪贴板；选区保留
        if self.selection.has_selection() {
            self.pending_copy = true;
            return;
        }
        match self.phase {
            // Idle：退出应用
            AppPhase::Idle => { self.running = false; }
            // PickingSession：无 agent 在跑，直接回 Idle（不走 Cancelling，否则锁 8s 无意义）
            AppPhase::PickingSession => { self.phase = AppPhase::Idle; }
            // 已经在 Cancelling：第二次 Ctrl+C 强制回 Idle（匹配 footer 提示 "⌃C force idle"）
            AppPhase::Cancelling => {
                self.phase = AppPhase::Idle;
                self.agent_rx = None;
                self.cancel_started = None;
            }
            // 正在跑 agent（Thinking/Streaming/ExecutingTools/WaitingPermission）：
            // 进入 Cancelling，保留 agent_rx 等后端确认取消（Done/Error）再回 Idle。
            // 若立即设 Idle + 丢弃 agent_rx，后端 session 仍 Running，立刻重发会撞
            // "Session is already running"（取消信号到 AgentLoop 处理有异步延迟）。
            _ => {
                self.runtime.abort_session(&self.session_id);
                self.finalize_streaming();
                self.entries.push(ChatEntry::SystemInfo { text: "(cancelled)".into() });
                self.phase = AppPhase::Cancelling;
                self.cancel_started = Some(Instant::now());
            }
        }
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

    /// 向上翻看（更老内容）：减小偏移。Shift+Up / PageUp。
    fn scroll_up(&mut self, lines: usize) {
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
        self.auto_scroll = false;
    }

    /// 向下翻看（更新内容）：增大偏移。Shift+Down / PageDown。
    /// 到底恢复跟随由渲染层按 total+visible 判定（此处不持有总行数）。
    fn scroll_down(&mut self, lines: usize) {
        self.scroll_offset = self.scroll_offset.saturating_add(lines);
    }

    /// 鼠标滚轮滚动：文档视图滚块树/编辑文本，对话视图滚聊天历史（每次 3 行）。
    pub fn wheel_scroll(&mut self, up: bool) {
        if self.view == AppView::Docs {
            let delta = 3usize;
            if self.docs.mode == DocsMode::Edit {
                // 编辑态：滚轮平移视口（不动光标位置，上限由渲染按文本行数截断）。
                // 光标被平移出视口时渲染会夹到可视边缘；按方向键移动经
                // clamp_scroll_to_cursor 重新锚定回视口（光标永远是编辑锚点）。
                if up {
                    self.docs.block_scroll = self.docs.block_scroll.saturating_sub(delta);
                } else {
                    self.docs.block_scroll = self.docs.block_scroll.saturating_add(delta);
                }
                return;
            }
            // 浏览态：有提示时滚提示内容，否则滚动文档列表（= 移动选中项，列表自动跟随）
            if !self.docs.status.is_empty() {
                if up {
                    self.docs.list_scroll = self.docs.list_scroll.saturating_sub(delta);
                } else {
                    self.docs.list_scroll = self.docs.list_scroll.saturating_add(delta);
                }
            } else {
                let n = self.docs.children_docs().len();
                if up {
                    self.docs.selected = self.docs.selected.saturating_sub(delta);
                } else if n > 0 {
                    self.docs.selected = (self.docs.selected + delta).min(n - 1);
                }
            }
            return;
        }
        // 对话视图：滚轮滚动聊天历史（复用 Shift+↑↓/PageUp/PageDown 的 scroll_offset 机制）。
        // 向上滚 = 翻看更老内容（auto_scroll 关闭）；向下滚回底部时渲染层恢复自动跟随。
        const WHEEL_LINES: usize = 3;
        if up {
            self.scroll_up(WHEEL_LINES);
        } else {
            self.scroll_down(WHEEL_LINES);
        }
    }

    // ── 鼠标选区（自建文本选择，对标 Claude Code）──

    pub fn selection_start(&mut self, col: u16, row: u16) {
        if let Some((abs, crel)) = self.selection_pos(col, row) {
            self.selection.start(abs, crel);
        }
    }
    pub fn selection_update(&mut self, col: u16, row: u16) {
        if let Some((abs, crel)) = self.selection_pos(col, row) {
            self.selection.update(abs, crel);
        }
    }
    /// 终端 cell (col,row) → (绝对视觉行, 列相对聊天区 x)。聊天区外返回 None。
    fn selection_pos(&self, col: u16, row: u16) -> Option<(usize, u16)> {
        let ca = self.chat_area;
        if row < ca.y || row >= ca.y + ca.height {
            return None;
        }
        let abs = self.scroll_offset + (row - ca.y) as usize;
        Some((abs, col.saturating_sub(ca.x)))
    }
    /// 释放：标记待复制，下帧 draw 提取文本 + OSC 52
    pub fn selection_finish(&mut self) {
        self.selection.finish();
        if self.selection.has_selection() {
            self.pending_copy = true;
        }
    }

    /// 鼠标单击（无拖拽）终端 row → 命中 thinking 折叠行则 toggle 该 entry 展开/折叠。
    /// thinking_click_rows 由上一帧渲染填充（渲染频率高，近似当前布局）。
    pub fn handle_thinking_click(&mut self, row: u16) {
        if let Some((_, idx)) = self.thinking_click_rows.iter().find(|(r, _)| *r == row).copied() {
            if self.thinking_expanded.contains(&idx) {
                self.thinking_expanded.remove(&idx);
            } else {
                self.thinking_expanded.insert(idx);
            }
            self.needs_redraw = true;
        }
    }

    /// 鼠标单击终端 row → 命中工具调用折叠行则 toggle 展开/收起（与 thinking 同模式）。
    pub fn handle_tool_click(&mut self, row: u16) {
        if let Some((_, idx)) = self.tool_click_rows.iter().find(|(r, _)| *r == row).copied() {
            if self.tool_expanded.contains(&idx) {
                self.tool_expanded.remove(&idx);
            } else {
                self.tool_expanded.insert(idx);
            }
            self.needs_redraw = true;
        }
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

    /// 当前 / 命令补全候选（Idle 且 input 以 / 开头时，按前缀过滤 COMMANDS）
    pub fn cmd_candidates(&self) -> Vec<&'static SlashCommand> {
        if self.phase != AppPhase::Idle || !self.input.starts_with('/') {
            return Vec::new();
        }
        // 出现空格 = 命令已补全、进入参数态（如 "/color red"），不再提示候选
        if self.input.contains(' ') {
            return Vec::new();
        }
        COMMANDS.iter().filter(|c| c.name.starts_with(&self.input)).collect()
    }

    /// 移动命令候选选中项（↑/↓ 在 input 以 / 开头时触发）
    pub fn move_cmd_selection(&mut self, up: bool) {
        let n = self.cmd_candidates().len();
        if n == 0 {
            return;
        }
        self.cmd_selected = if up {
            self.cmd_selected.saturating_sub(1)
        } else {
            (self.cmd_selected + 1).min(n - 1)
        };
    }

    /// Tab 补全：单候选直接补全；多候选补全到当前选中项
    fn complete_command(&mut self) {
        let cands: Vec<&str> = self.cmd_candidates().iter().map(|c| c.name).collect();
        match cands.len() {
            0 => {}
            1 => {
                self.input = format!("{} ", cands[0]);
                self.cursor = self.char_count();
            }
            _ => {
                let chosen = cands[self.cmd_selected.min(cands.len() - 1)];
                if self.input.trim() != chosen {
                    self.input = format!("{} ", chosen);
                    self.cursor = self.char_count();
                }
            }
        }
    }

    fn submit_input(&mut self) {
        let text = self.input.trim().to_string();
        if text.is_empty() { return; }
        if text.starts_with('/') {
            // 纯 `/` 提交（无命令名）：提示补全，不清空输入
            if text == "/" {
                self.entries.push(ChatEntry::SystemInfo {
                    text: "输入命令名，或按 Tab 补全（/help 查看全部）".into(),
                });
                return;
            }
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
        self.streaming_thinking.clear();
        self.auto_scroll = true;

        self.pending_message = Some(text);
    }

    pub async fn send_pending_message(&mut self) {
        let Some(text) = self.pending_message.take() else { return };
        // 发消息前拉取 VSCode IDE 上下文（当前文件/光标/选区），渲染成前缀注入。
        // 降级：扩展未运行（连接失败/超时）→ 原样发送，不阻塞。
        let text = if let Some(ctx) = crate::tui::ide_context::fetch_ide_context(&self.working_dir.to_string_lossy()).await {
            crate::tui::ide_context::render_prompt_context(&ctx, &text)
        } else {
            text
        };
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

    /// 应用待切换的模型（/model <名称> 触发，tick 循环异步执行）。
    pub async fn apply_pending_model(&mut self) {
        let Some(model) = self.pending_model.take() else { return };
        match self.runtime.set_session_model(&self.session_id, model.clone()).await {
            Ok(()) => {
                self.model = model.clone();
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("✓ 模型切换 → {}", model),
                });
            }
            Err(e) => {
                self.entries.push(ChatEntry::Error { text: e });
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
        self.streaming_thinking.clear();
        self.agent_rx = None;
        self.input.clear();
        self.cursor = 0;
        self.scroll_offset = 0;
        self.auto_scroll = true;
        self.phase = AppPhase::Idle;
        self.entries.push(ChatEntry::SystemInfo { text: "✓ 会话已恢复".into() });
    }

    /// 刷新 git 状态（tick 定期调用；spawn_blocking 避免 IO 阻塞 event loop）。
    pub async fn refresh_git(&mut self) {
        let dir = self.working_dir.clone();
        let (branch, dirty) = tokio::task::spawn_blocking(move || read_git_status(&dir))
            .await
            .unwrap_or((None, 0));
        self.git_branch = branch;
        self.git_dirty = dirty;
    }

    /// Cancelling 兜底：后端确认取消可能卡在 provider 请求（流式不立即中断）迟迟不达，
    /// 超时（8s）强制回 Idle，避免永久锁住输入。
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

    pub fn poll_agent_events(&mut self) {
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

    fn finalize_streaming(&mut self) {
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

    fn handle_slash_command(&mut self, cmd: &str) {
        match cmd {
            "/quit" | "/exit" => self.running = false,
            "/help" => {
                self.entries.push(ChatEntry::SystemInfo { text: "Commands".into() });
                for c in COMMANDS {
                    self.entries.push(ChatEntry::SystemInfo {
                        text: format!("  {:<12} {}", c.name, c.desc),
                    });
                }
                self.entries.push(ChatEntry::SystemInfo { text: "Keys".into() });
                let keys: &[(&str, &str)] = &[
                    ("Enter", "Send message"),
                    ("Shift+Enter", "New line"),
                    ("Tab", "Complete /command"),
                    ("Ctrl+C", "Cancel reply / Exit"),
                    ("Shift+↑/↓", "Scroll chat"),
                    ("↑/↓", "History / pick command"),
                ];
                for (k, d) in keys {
                    self.entries.push(ChatEntry::SystemInfo {
                        text: format!("  {:<12} {}", k, d),
                    });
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
            // 无参：列出当前模型 + 全部可用模型（路由层）
            "/model" => {
                let models = self.runtime.list_models();
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("Model: {}\n可用（/model <名称> 切换）: {}", self.model, models.join(", ")),
                });
            }
            // 带参：切换模型（pending，tick 异步执行）
            cmd if cmd.starts_with("/model ") => {
                let name = cmd[7..].trim().to_string();
                if name.is_empty() {
                    let models = self.runtime.list_models();
                    self.entries.push(ChatEntry::SystemInfo {
                        text: format!("Model: {}\n可用: {}", self.model, models.join(", ")),
                    });
                } else if self.runtime.resolve_model(&name).is_some() {
                    self.pending_model = Some(name);
                } else {
                    self.entries.push(ChatEntry::Error {
                        text: format!("模型 '{name}' 未注册（/model 查看可用）"),
                    });
                }
            }
            // 配色方案：无参列出全部（标星当前），带参切换
            "/theme" => {
                let names = crate::tui::ui::theme::Theme::names();
                let current = crate::tui::ui::theme::current_name();
                let list: Vec<String> = names
                    .iter()
                    .map(|n| if *n == current { format!("★ {n}") } else { format!("  {n}") })
                    .collect();
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("Theme: {current}\n切换（/theme <名称>）:\n{}", list.join("\n")),
                });
            }
            cmd if cmd.starts_with("/theme ") => {
                let name = cmd[7..].trim().to_string();
                crate::tui::ui::theme::set(crate::tui::ui::theme::Theme::from_name(&name));
                let applied = crate::tui::ui::theme::current_name();
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("配色已切换 → {applied}"),
                });
            }
            "/cost" => {
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("Tokens — input: {}, output: {}", self.total_input_tokens, self.total_output_tokens),
                });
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
                                entries.push(ChatEntry::AssistantText { text: text.clone(), thinking: None, parsed: OnceCell::new() });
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

/// 读取 git 状态：分支名 + 未提交改动文件数。不在 git 仓库或 git 不可用则返回 (None, 0)。
/// 一次 `git status -b --porcelain` 同时拿到两者：首行 "## branch..."，其余每行是一个改动文件。
fn read_git_status(dir: &std::path::Path) -> (Option<String>, u32) {
    use std::process::Command;
    let out = match Command::new("git")
        .args(["status", "-b", "--porcelain"])
        .current_dir(dir)
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return (None, 0),
    };
    let s = String::from_utf8_lossy(&out.stdout);
    let mut lines = s.lines();
    // 首行 "## master...origin/master" 或 detached "## HEAD (no branch)"
    let branch = lines.next().and_then(|h| {
        h.strip_prefix("## ").map(|r| {
            let name = r.split("...").next().unwrap_or(r);
            name.split_whitespace().next().unwrap_or(name).to_string()
        })
    });
    let dirty = lines.filter(|l| !l.is_empty()).count() as u32;
    (branch, dirty)
}

/// 格式化 token 数为紧凑显示：1234 → "1.2k"，1234567 → "1.2M"
pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}
