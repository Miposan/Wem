//! App — TUI 应用状态机
//!

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;
use tokio::sync::broadcast;

use wem_core::agent::permission::{ApprovalDecision, Behavior, PermissionMode, RuleUpdate, RuleValue};
use wem_core::agent::provider::{ContentBlock, Message, Role};
use wem_core::agent::session::{AgentEvent, SessionSummary};

use crate::tui::docs::{DocsMode, DocsState};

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
    SlashCommand { name: "/stats", desc: "Show agent run stats" },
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

    // Agent（走 WS 连 daemon，不再进程内直连）
    pub client: Arc<dyn crate::tui::daemon_api::DaemonApi>,
    /// 缓存：可用模型列表（/model 命令读，避免同步方法里 async 取）
    pub models: Vec<String>,
    pub session_id: String,
    pub(crate) agent_rx: Option<broadcast::Receiver<AgentEvent>>,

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
    /// /resume 触发：加载会话摘要浮层（tick 异步执行）
    pub pending_resume_picker: bool,
    /// /new 触发：创建新会话（tick 异步执行）
    pub pending_new_session: bool,
    /// /stats 触发：取全局统计（tick 异步执行）
    pub pending_stats: bool,
    /// 文档视图待处理按键（handle_key 是 sync，docs.handle_key 是 async，tick 处理）
    pub pending_docs_key: Option<KeyEvent>,
    /// Tab 切到文档视图时待刷新（tick 异步刷新文档列表）
    pub pending_docs_refresh: bool,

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
    /// Jump to bottom 按钮的本帧终端矩形（滚动脱离最新内容时底部浮动按钮）
    pub jump_to_bottom_btn: Option<ratatui::layout::Rect>,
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
    pub async fn new(client: Arc<dyn crate::tui::daemon_api::DaemonApi>, model: String) -> Self {
        // 创建默认 session（走 WS）
        let opts = crate::tui::daemon_api::CreateSessionOpts {
            model: Some(model.clone()),
            temperature: None,
            max_context_tokens: None,
            system_prompt: None,
            working_dir: None,
            allowed_tools: None,
        };
        let session_id = client.create_session(Some(opts)).await.unwrap_or_default();

        // 预加载可用模型列表（/model 命令缓存读）
        let models = client.list_models().await.unwrap_or_default();

        // 初始 git 状态（分支 + 改动数）—— 仍本地读 .git
        let working_dir = std::env::current_dir().unwrap_or_default();
        let (git_branch, git_dirty) = read_git_status(&working_dir);

        // 加载文档列表（文档视图初始数据，走 WS）
        let docs = client.list_documents().await.unwrap_or_default();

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
            client,
            models,
            session_id,
            agent_rx: None,
            running: true,
            pending_message: None,
            pending_approval: None,
            pending_permission_ctx: None,
            permission_mode: PermissionMode::Bypass,
            pending_model: None,
            resume_items: Vec::new(),
            resume_selected: 0,
            pending_resume: None,
            pending_resume_picker: false,
            pending_new_session: false,
            pending_stats: false,
            pending_docs_key: None,
            pending_docs_refresh: false,
            needs_redraw: true,
            thinking_expanded: HashSet::new(),
            thinking_click_rows: Vec::new(),
            tool_expanded: HashSet::new(),
            tool_click_rows: Vec::new(),
            mouse_down_terminal: None,
            jump_to_bottom_btn: None,
            cancel_started: None,
            docs_cursor: None,
            chat_visual: Vec::new(),
        }
    }

    fn byte_pos(&self, char_idx: usize) -> usize {
        self.input.char_indices().nth(char_idx).map(|(i, _)| i).unwrap_or(self.input.len())
    }

    pub(crate) fn char_count(&self) -> usize {
        self.input.chars().count()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        // Ctrl+C 始终生效（中止当前请求 / 退出）
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.handle_ctrl_c();
            return true;
        }

        // 文档视图：委托给 docs 模块处理按键（编辑/导航/块操作全在 docs.rs）
        // docs.handle_key 是 async（走 WS），这里存 pending，tick 里异步执行。
        if self.view == AppView::Docs {
            self.pending_docs_key = Some(key);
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
                self.pending_docs_refresh = true;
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
                // abort 走 WS（异步），fire-and-forget：反正进入 Cancelling 等后端 Done
                let client = self.client.clone();
                let sid = self.session_id.clone();
                tokio::spawn(async move {
                    let _ = client.abort_session(&sid).await;
                });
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
        // 消息来源注入：把「用户请求」之外的上下文（IDE / 权限 / 环境）渲染成
        // 各自的 `<wem_context source="...">` 自描述块，拼在用户请求前。
        // 对标 Codex ContextualUserFragment——模型能区分"环境给的"与"用户说的"，
        // 超限时可按来源裁剪。用户请求保持原样。
        use wem_core::agent::context_fragment::ContextFragment;
        let mut parts: Vec<String> = Vec::new();
        // 1. IDE 上下文（扩展未运行 → 降级跳过，不阻塞）
        if let Some(ctx) = crate::tui::ide_context::fetch_ide_context(&self.working_dir.to_string_lossy()).await {
            parts.push(ctx.render());
        }
        // 2. 权限画像（bypass 模式等）
        parts.push(
            wem_core::agent::context_fragment::SimpleFragment::new(
                "permissions",
                format!("mode: {}", crate::tui::ui::theme::mode_label(self.permission_mode)),
            )
            .render(),
        );
        // 3. 环境（工作目录 + git）
        let mut env = format!("working_dir: {}\n", self.working_dir.display());
        if let Some(branch) = &self.git_branch {
            env.push_str(&format!("git_branch: {branch}"));
            if self.git_dirty > 0 {
                env.push_str(&format!(" ({} uncommitted)", self.git_dirty));
            }
            env.push('\n');
        }
        parts.push(wem_core::agent::context_fragment::SimpleFragment::new("environment", env).render());

        let text = format!("{}\n\n{}", parts.join("\n\n"), text);
        match self.client.start_chat(&self.session_id, &text, "cli").await {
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
        match self.client.resolve_permission(&self.session_id, &decision).await {
            Ok(()) => self.entries.push(ChatEntry::SystemInfo { text: label }),
            Err(e) => self.entries.push(ChatEntry::Error {
                text: format!("审批失败：{}", e),
            }),
        }
    }

    /// 应用待切换的模型（/model <名称> 触发，tick 循环异步执行）。
    pub async fn apply_pending_model(&mut self) {
        let Some(model) = self.pending_model.take() else { return };
        match self.client.set_session_model(&self.session_id, &model).await {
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
    pub(crate) async fn open_session_picker(&mut self) {
        self.resume_items = self.client.list_session_summaries().await.unwrap_or_default();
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
        let (messages, mode) = match self.client.get_session(&id).await {
            Ok(v) => v,
            Err(e) => {
                self.entries.push(ChatEntry::Error { text: format!("会话不存在: {e}") });
                self.phase = AppPhase::Idle;
                return;
            }
        };
        let entries = rebuild_entries(&messages);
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

    /// 创建新会话（/new 触发，tick 异步执行）。成功后走 pending_resume 恢复路径。
    pub async fn create_new_session(&mut self) {
        let opts = crate::tui::daemon_api::CreateSessionOpts {
            model: Some(self.model.clone()),
            temperature: None,
            max_context_tokens: None,
            system_prompt: None,
            working_dir: None,
            allowed_tools: None,
        };
        match self.client.create_session(Some(opts)).await {
            Ok(new_id) => self.pending_resume = Some(new_id),
            Err(e) => self.entries.push(ChatEntry::Error { text: format!("创建会话失败: {e}") }),
        }
    }

    /// 展示全局运行统计（/stats 触发，tick 异步执行）。
    pub async fn show_stats(&mut self) {
        match self.client.stats().await {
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
                self.entries.push(ChatEntry::SystemInfo { text: lines.join("\n") });
            }
            Err(e) => self.entries.push(ChatEntry::Error { text: format!("stats 失败: {e}") }),
        }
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
                            // 上下文压缩摘要（context.rs 注入）是系统内容，不是用户提问——
                            // 归为 SystemInfo，避免 pin 误匹配、也避免按用户消息渲染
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
