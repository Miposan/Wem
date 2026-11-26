//! 执行单元与观察视图状态机
//!
//! 会话名下的执行单元（主 agent / 子 agent / 后台任务）由 roster 推送维护；
//! 观察目标决定主区画谁。三个概念：
//! - state：UnitsState / ObserveTarget / SubUsage 与单元可见性判据
//! - active_view：当前视图（主对话 / 子 agent / 任务）的分派
//! - visual_cache：任务视图的视觉行缓存（键不匹配才重建）

mod active_view;
mod state;
pub mod visual_cache;

pub(crate) use state::unit_shown;
pub use state::{EntityStatus, ObserveTarget, SubUsage, UnitsState};
