//! 浮层与整块浮起的页面状态机
//!
//! - state：居中浮层（OverlayState / OverlayKind）与列表导航的公共实现
//! - config_form：/config 模型配置表单（四层：列表 → 编辑 / 模型选择）
//! - context_view：下一次 Step 上下文的只读快照页

pub mod config_form;
mod context_view;
mod state;

pub use context_view::{ContextSection, ContextViewState};
pub use state::{OverlayKind, OverlayState};
pub(crate) use state::{fuzzy_contains, list_nav_key};
