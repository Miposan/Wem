//! Wem Daemon — HTTP/WS 适配层
//!
//! 将 wem-core 的能力暴露为 HTTP API（settings + health）+ WS JSON-RPC（agent + knowledge）。
//! 依赖 wem-core（纯逻辑）+ axum（HTTP/WS）。本 crate 不含业务逻辑。
//!
//! 本 crate 是纯库：服务模式入口在 daemon_main（由 wem 主二进制的
//! `wem daemon` 子命令调用，与终端客户端同一份 exe）。

#![warn(unreachable_pub)]

mod state;
pub mod config_file;
pub mod config_watcher;
pub mod daemon_main;
pub mod init;
pub mod logging;
pub mod server;
pub mod ws;
pub mod settings;

pub use state::DaemonState;
