//! ChatState — 对话状态机（模块入口）
//!
//! 纯对话显示逻辑，不依赖 input/agent。一个对话视图 = 条目状态 + 滚动状态：
//! - entry：条目类型、工具卡分组判定、参数摘要与未知结果收尾
//! - blocks：逐块渲染缓存（块、块键、失效粒度、流式渲染状态）
//! - state：ChatState 怎么变，以及 ChatView 的组合
//! - projection：Message 到 ChatEntry 的唯一投影（实时与重建两条路径共用）
//! - stream_pacer：流式正文的匀速显形泵（ChatState 的字段）
//! - scroll：滚动 + 鼠标选区状态（ChatView 的第二个字段）

mod blocks;
mod entry;
mod projection;
mod scroll;
mod state;
pub mod stream_pacer;

pub use blocks::{ChatRender, FenceRender, StreamingRender, VisualBlock};
pub(crate) use blocks::{Region, block_of, fill_key, fill_regions, region_animating};
pub(crate) use entry::settle_stuck_entries;
pub use entry::{
    ChatEntry, ThinkingKey, ToolCallStatus, args_description, group_is_edit, summarize_args,
    tool_groups,
};
pub use projection::project_message;
pub use scroll::ScrollState;
pub use state::{ChatState, ChatView};
