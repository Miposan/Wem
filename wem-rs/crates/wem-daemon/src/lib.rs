//! Wem Daemon — HTTP/WS 适配层
//!
//! 将 wem-agent 与 wem-knowledge 的能力暴露为 HTTP（health）+ WS JSON-RPC
//! （agent / settings / audio / knowledge）。
//! 依赖这两个 crate（纯逻辑）+ axum（HTTP/WS）。本 crate 只做适配和错误翻译，
//! 不含业务逻辑。
//!
//! 本 crate 是纯库：服务模式入口在 daemon_main（由 wem 主二进制的
//! `wem daemon` 子命令调用，与终端客户端同一份 exe）。

#![warn(unreachable_pub)]

// 库的唯一外部消费者是 wem 主二进制（只调 daemon_main::run_daemon）；
// 其余模块都是服务模式的内部构件，不进公共 API 面
pub mod daemon_main;

mod config_file;
mod config_watcher;
mod error;
mod init;
mod knowledge;
mod logging;
mod process_lifetime;
mod retirement;
mod server;
mod settings;
mod state;
mod ws;

pub(crate) use state::DaemonState;
