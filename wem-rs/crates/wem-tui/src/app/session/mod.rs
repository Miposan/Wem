//! 会话状态机
//!
//! - ops：会话列表加载、恢复 / 创建、统计与本地状态（tui-state.json）读写
//! - landing：启动页状态（会话选择 / 新建 / 删除）

mod landing;
pub mod ops;

pub use landing::{LandingScope, LandingState};
