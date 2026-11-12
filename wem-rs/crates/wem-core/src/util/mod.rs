//! 纯工具函数
//!
//! 零外部依赖的算法、辅助函数。
//! 与 service 层的区别：这里不涉及数据库、业务逻辑，只有纯计算。
//! 项目相关计算在 wem-protocol/src/project.rs（三端共用，客户端不依赖 core）。

pub mod text;
pub mod time;

pub use text::truncate_chars;
pub use time::{now_iso, now_unix_ms};
