//! Wem Daemon — HTTP/WS 适配层
//!
//! 将 wem-core 的能力暴露为 HTTP API（settings + health）+ WS JSON-RPC（agent + knowledge）。
//! 依赖 wem-core（纯逻辑）+ axum（HTTP/WS）。本 crate 不含业务逻辑。

mod agent_handler;
mod jsonrpc;
pub mod ws;
pub mod server;
mod settings;
mod dto;

pub use server::build_app;
pub use agent_handler::{AgentConfigInfo, AgentState};
pub use dto::ApiResponse;
