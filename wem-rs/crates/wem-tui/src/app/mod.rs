//! App — TUI 应用状态机（模块入口）
//!
//! 一个 App 由几个状态机组合而成，一个状态机一个目录：
//! - root — App 根状态：本体（App / AppPhase / Modal）与它直接持有的三块
//!   （通信腿 / 环境快照 / 运行态判据）
//! - chat — 对话：条目、逐块渲染缓存、消息投影、流式显形泵、滚动与选区
//! - units — 执行单元与观察视图：名册、观察目标、当前视图分派
//! - render_cache — 渲染缓存的键与失效：对话块与任务视图共用一套
//! - session — 会话：列表 / 恢复 / 创建 / 统计，以及启动页
//! - overlay — 浮层与整块浮起的页面：通用浮层、/config 表单、/context 页
//! - input — 输入编辑状态与提交前的文本处理
//! - key_handling — 键盘事件语义（指针事件在同级的 mouse_ops.rs）
//! - agent_events — 事件怎么落回界面状态
//! - async_ops — 用户动作怎么变成后台命令、结果怎么回来
//!
//! 顶层另有 tool_display.rs：工具展示语义表（ui 也从这里取，方向单一）。
//! 命令表在 tui 根 commands.rs。
//!
//! 各子目录的模块同时按搬家前的路径转出，`crate::app::X` 的既有引用不必改。

pub mod agent_events;
pub mod async_ops;
pub mod chat;
pub mod input;
pub mod key_handling;
pub mod mouse_ops;
pub mod overlay;
pub mod render_cache;
pub mod root;
pub mod session;
pub mod tool_display;
pub mod units;

// ─── 搬家前的模块路径（crate::app::<mod>）转出 ──────────────────

pub use chat::stream_pacer;
pub use overlay::config_form;
pub use root::{agent_comm, env};
pub use session::ops as session_ops;

// ─── 名字转出 ───────────────────────────────────────────────

pub use chat::stream_pacer::StreamPacer;
pub use chat::{
    ChatEntry, ChatState, ChatView, ScrollState, ThinkingKey, ToolCallStatus, args_description,
    project_message, summarize_args,
};
pub use input::{InputState, split_image_refs};
pub use overlay::{ContextSection, ContextViewState, OverlayKind, OverlayState};
pub use root::{AgentComm, App, AppPhase, EnvInfo, Modal, PendingPermissionCtx};
pub use session::{LandingScope, LandingState};
pub use units::{ObserveTarget, UnitsState};
