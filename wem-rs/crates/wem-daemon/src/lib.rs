//! Wem Daemon — HTTP/WS 适配层
//!
//! 将 wem-agent 与 wem-knowledge 的能力暴露为 HTTP（health / assets）+ WS JSON-RPC
//! （agent / settings / audio / knowledge）。依赖这两个 crate（纯逻辑）+ axum；
//! 本 crate 只做适配和错误翻译，不含业务逻辑。
//!
//! 目录按变化理由分组，层从下往上：
//! - api — 接入层：/ws 的线上形状、唯一的 method → 处理函数路由表（mod）、
//!   axum 路由与 HTTP 端点（server）、错误翻译（error）、线上那半边（wire）
//! - config — 配置这条链：wem.json 的读写与原子落盘（file）、落盘前的取值校验
//!   与打码判定（validate）、用户设置（settings）、改了自动生效的热重载（watch）
//! - knowledge — 应用层：知识库的用例入口
//! - process — 进程层面的兜底：日志（logging）、子进程收尾（process_lifetime）、
//!   没有连接又没有活干时退休（retirement）
//! - init / state / mcp_align — 装配、进程内状态、MCP 对齐的后台调度
//! - daemon_main — 服务模式入口（wem 主二进制的 wem daemon 子命令调用）

#![warn(unreachable_pub)]

// 库的唯一外部消费者是 wem 主二进制（只调 daemon_main::run_daemon）；
// 其余模块都是服务模式的内部构件，不进公共 API 面
pub mod daemon_main;

mod api;
mod config;
mod init;
mod knowledge;
mod mcp_align;
mod process;
mod state;

#[cfg(test)]
mod tests;

pub(crate) use state::DaemonState;
