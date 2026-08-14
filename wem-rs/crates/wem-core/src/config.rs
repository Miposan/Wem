//! 全局配置 —— 类型与加载逻辑已下沉到 `wem-protocol`
//!
//! 客户端（读端口/主题/默认模型）和服务端（初始化 provider/tools）共享同一份配置，
//! 因此 `Config` 属于协议契约。这里 re-export，让内核/daemon 继续用
//! `wem_core::config::{load, Config, ...}` 而无需感知协议层路径。

pub use wem_protocol::config::{
    load, AgentSettings, Config, DatabaseConfig, McpServerConfig, ServerConfig,
};
