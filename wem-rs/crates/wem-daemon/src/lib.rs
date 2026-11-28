//! Wem Daemon — HTTP/WS 适配层
//!
//! 将 wem-agent 与 wem-knowledge 的能力暴露为 HTTP（health / assets）+ WS JSON-RPC
//! （agent / settings / audio / knowledge）。
//! 依赖这两个 crate（纯逻辑）+ axum（HTTP/WS）。本 crate 只做适配和错误翻译，
//! 不含业务逻辑。
//!
//! 层从下往上：api（接入）认识 knowledge / settings / config_file（应用），
//! 应用层认识 state（进程内状态）与下层 crate。
//!
//! - api — 接入层：/ws 的线上形状与唯一的 method → 处理函数路由表
//! - knowledge / settings / config_file / config_validate / config_secrets /
//!   config_watcher / mcp_align — 应用层：用例入口、设置落盘、配置的构建与提交、
//!   写配置前的取值校验与打码判定、MCP 对齐的后台调度
//! - state / init / server / retirement / logging / process_lifetime — 进程与
//!   连接的装配、监听、退休、日志与子进程收尾
//! - daemon_main — 服务模式入口（wem 主二进制的 wem daemon 子命令调用）
//!
//! 本 crate 是纯库：服务模式入口在 daemon_main（由 wem 主二进制的
//! wem daemon 子命令调用，与终端客户端同一份 exe）。

#![warn(unreachable_pub)]

// 库的唯一外部消费者是 wem 主二进制（只调 daemon_main::run_daemon）；
// 其余模块都是服务模式的内部构件，不进公共 API 面
pub mod daemon_main;

mod api;
mod config_file;
mod config_secrets;
mod config_validate;
mod config_watcher;
mod init;
mod knowledge;
mod logging;
mod mcp_align;
mod process_lifetime;
mod retirement;
mod server;
mod settings;
mod state;

#[cfg(test)]
mod test_support;

pub(crate) use state::DaemonState;
