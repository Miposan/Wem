//! Wem Agent — 会话层与应用层的公共 API
//!
//! 内核（领域与执行）在 wem-agent-core；本 crate 只放会话编排、落库、音频与
//! 产品配置合流。time 在内核、folder 在本 crate，都按原路径再导出
//!（wem_agent::folder / wem_agent::time），daemon / TUI / CLI 的引用零改动。

#![warn(unreachable_pub)]

pub mod agent;
pub mod audio;
pub mod repo;
pub mod text;

// 时间格式化在内核；文件夹采集在本 crate——都按原路径转出
pub use crate::agent::folder;
pub use wem_agent_core::agent::time;

#[cfg(test)]
mod tests;
