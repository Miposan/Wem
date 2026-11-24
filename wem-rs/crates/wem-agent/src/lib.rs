//! Wem Agent — agent 内核的公共 API
//!
//! CLI 和集成测试通过此文件访问内核模块。

#![warn(unreachable_pub)]

pub mod agent;
pub mod audio;
pub mod config;
pub mod project;
pub mod repo;
pub mod util;
