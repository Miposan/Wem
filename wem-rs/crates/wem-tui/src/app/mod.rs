//! App — TUI 应用状态机（子模块入口）
//!
//! App struct 按职责拆分为子 struct + 分文件 impl 块：
//! - 子 struct（数据）：input / chat / scroll / agent_comm / session_picker / env
//! - impl 块（逻辑）：key_handling / agent_events / session_ops / mouse_ops
//!
//! 本文件只含 App struct 定义、构造函数和共享小类型（AppView/AppPhase/spinner 辅助）。
//! 命令表在 tui 根 `commands.rs`；会话恢复重建在 `session_ops.rs`；
//! git 状态采集在 `env.rs`。

pub mod docs_state;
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

use std::sync::Arc;

use crossterm::event::KeyEvent;

use crate::app::docs_state::DocsState;

// ─── 常量/枚举/辅助 ─────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppView { Chat, Docs }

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
    pub async fn new(client: Arc<dyn crate::daemon_api::DaemonApi>, model: String) -> Self {
        let opts = wem_protocol::chat_room::CreateChatRoomRequest {
            model: Some(model.clone()),
            ..Default::default()
        };
        let chat_room_id = client.create_chat_room(Some(opts)).await.unwrap_or_default();
        let models = client.list_models().await.unwrap_or_default();
        let working_dir = std::env::current_dir().unwrap_or_default();
        let (git_branch, git_dirty) = env::read_git_status(&working_dir);
        let docs = client.list_documents().await.unwrap_or_default();

        Self {
            input: InputState::new(),
            chat: ChatState::new(),
            scroll: ScrollState::new(),
            agent: AgentComm::new(client, models, chat_room_id),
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
