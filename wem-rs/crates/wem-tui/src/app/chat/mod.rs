//! ChatState — 对话条目状态（消息列表 / 流式缓冲 / 折叠状态，模块入口）
//!
//! 纯对话显示逻辑，不依赖 input/scroll/agent。三个概念：
//! - entry：条目类型、工具卡分组判定、参数摘要与未知结果收尾
//! - blocks：逐块渲染缓存（块、块键、失效粒度、流式渲染状态）
//! - state：ChatState 怎么变，以及 ChatView 的组合

mod blocks;
mod entry;
mod state;

pub use blocks::{BlockKey, ChatRender, FenceRender, StreamingRender, VisualBlock};
pub(crate) use blocks::{Dirty, Region};
pub(crate) use entry::settle_stuck_entries;
pub use entry::{
    ChatEntry, ThinkingKey, ToolCallStatus, args_description, group_is_edit, summarize_args,
    tool_groups,
};
pub use state::{ChatState, ChatView};
