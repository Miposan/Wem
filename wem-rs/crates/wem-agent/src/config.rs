//! 全局配置 —— 类型与加载逻辑已下沉到 wem-protocol
//!
//! Config 类型属于协议契约（两端共用形状）。这里 re-export 让内核继续用
//! wem_agent::config::Config 路径；执行函数（load 等）在 wem-daemon 的 config_file。

pub use wem_protocol::config::{
    AgentSettings, Config, DatabaseConfig, McpServerConfig, ServerConfig,
};
