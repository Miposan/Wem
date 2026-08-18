//! Wem Daemon — HTTP/WS 适配层
//!
//! 将 wem-core 的能力暴露为 HTTP API（settings + health）+ WS JSON-RPC（agent + knowledge）。
//! 依赖 wem-core（纯逻辑）+ axum（HTTP/WS）。本 crate 不含业务逻辑。
//!
//! 服务端二进制入口在 main.rs（wem-daemon）；库供初始化/测试复用。

mod agent_handler;
pub mod config_watcher;
pub mod init;
pub mod logging;
pub mod server;
pub mod ws;
mod settings;

pub use agent_handler::{AgentConfigInfo, AgentState};
