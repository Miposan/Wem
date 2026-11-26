//! 对话区渲染 —— 对话条目、流式文本、工具卡片、观察视图
//!
//! 渲染管线（逐块增量，长对话不再每帧全量重建）：
//! 1. ensure_blocks 按「块」（单个条目 / 一个同类工具组）维护渲染缓存：只有
//!    内容版本或展开态变了的块重建，其余整体复用（视觉行 + 点击目标）
//! 2. 流式段分「思考 + 正文」；正文的增量渲染见 streaming（稳定前缀缓存 +
//!    未闭合围栏增量高亮）
//! 3. 各段/块取 [offset, offset+visible) 虚拟窗口拼行渲染（长对话只画可见行）
//! 4. 边缘指示、Jump to bottom 按钮、顶部吸附最近用户消息（对标 Claude Code）
//!
//! 配色统一走 theme（对标 Claude Code 语义化真彩色）。
//!
//! - entries / tool_cards / view — 主对话的条目、工具卡与渲染管线
//! - streaming — 流式正文的增量渲染（流式状态在 app::chat::blocks）
//! - observe — 非主视图的主区渲染（子 agent 对话流 / 后台任务输出）

mod entries;
pub mod observe;
pub mod streaming;
mod tool_cards;
mod view;

pub use view::{full_visual_of, render_in_area, render_view};
