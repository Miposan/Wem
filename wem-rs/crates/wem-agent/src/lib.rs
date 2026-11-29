//! Wem Agent — agent 内核的公共 API
//!
//! CLI 和集成测试通过此文件访问内核模块。

#![warn(unreachable_pub)]

pub mod agent;
pub mod audio;
pub mod folder;
pub mod repo;
pub mod text;
pub mod time;

#[cfg(test)]
mod tests;
