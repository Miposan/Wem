//! App — TUI 应用状态机（子模块入口）
//!
//! App struct 按职责拆分为子 struct + 分文件 impl 块：
//! - 子 struct（数据）：input / chat / scroll / agent_comm / session_picker / env
//! - impl 块（逻辑）：key_handling / agent_events / session_ops / mouse_ops
//!
//! 本文件只含 struct 定义、构造函数、类型导出和辅助函数。

pub mod input;
pub mod chat;
pub mod scroll;
pub mod agent_comm;
pub mod session_picker;
pub mod env;
pub mod key_handling;
pub mod agent_events;
pub mod session_ops;
pub mod mouse_ops;

// Re-export 子 struct 和核心类型
pub use input::InputState;
pub use chat::{ChatState, ChatEntry, ToolCallStatus, format_args_json};
pub use scroll::ScrollState;
pub use agent_comm::{AgentComm, PendingPermissionCtx};
pub use session_picker::SessionPicker;
pub use env::EnvInfo;

use std::collections::HashMap;
use std::sync::Arc;

use crossterm::event::KeyEvent;

use wem_core::agent::provider::{ContentBlock, Message, Role};

use crate::tui::docs::DocsState;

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
}

// ─── 会话恢复辅助 ──────────────────────────────────────────

pub(crate) fn rebuild_entries(messages: &[Message]) -> Vec<ChatEntry> {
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
