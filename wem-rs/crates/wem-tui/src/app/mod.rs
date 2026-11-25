//! App — TUI 应用状态机（模块入口）
//!
//! 状态本体在 state.rs；一次用户动作怎么变成后台命令、结果怎么回来，在
//! async_ops/。其余各模块按职责分文件：
//! - 子 struct（数据）：input / chat / scroll / agent_comm / overlay / env
//! - impl 块（逻辑）：key_handling / agent_events / session_ops / mouse_ops
//!
//! 命令表在 tui 根 commands.rs；会话恢复重建在 session_ops.rs；
//! git 状态采集在 env.rs。

pub mod active_view;
pub mod agent_comm;
pub mod agent_events;
pub mod async_ops;
pub mod chat;
pub mod config_form;
pub mod context_view;
pub mod env;
pub mod image_refs;
pub mod input;
pub mod key_handling;
pub mod landing;
pub mod mouse_ops;
pub mod overlay;
pub mod projection;
pub mod scroll;
pub mod session_ops;
mod stall;
pub mod state;
pub mod stream_pacer;
pub mod tool_display;
pub mod units;
pub mod visual_cache;

// Re-export 子 struct 和核心类型
pub use agent_comm::{AgentComm, PendingPermissionCtx};
pub use chat::{
    ChatEntry, ChatState, ChatView, ThinkingKey, ToolCallStatus, args_description, summarize_args,
};
pub use context_view::{ContextSection, ContextViewState};
pub use env::EnvInfo;
pub use image_refs::split_image_refs;
pub use input::InputState;
pub use landing::{LandingScope, LandingState};
pub use overlay::{OverlayKind, OverlayState};
pub use projection::project_message;
pub use scroll::ScrollState;
pub use state::{App, AppPhase, Modal};
pub use stream_pacer::StreamPacer;
pub use units::{ObserveTarget, UnitsState};
