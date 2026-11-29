//! daemon 模式入口 — wem daemon 子命令的实现
//!
//! 常驻进程：持有 AgentRuntime + SQLite + 工具注册表，是唯一的状态权威。
//! TUI（wem）和桌面端（Electron）都是它的客户端，通过 WebSocket 连接。
//! 生命周期由客户端驱动：客户端全部断开、又没有活干，连续空置一段时间后自动退休
//! （process/retirement 的 retirement_watchdog）——不脱离客户端独立存在。

use crate::process::{logging, process_lifetime};

/// 启动 daemon 服务（阻塞常驻）。参数由 wem 主入口解析后传入。
pub async fn run_daemon(host: &str, port: u16) -> Result<(), std::io::Error> {
    logging::init();
    process_lifetime::install();
    let ctx = crate::init::init().await;
    // wem.json 变更自动热重载（providers/hooks 下一轮 loop 生效，无感）
    crate::config::watch::spawn(ctx.daemon_state.clone());
    let addr = format!("{host}:{port}");
    crate::api::run_server(&addr, ctx).await
}
