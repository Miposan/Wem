//! daemon 模式入口 — wem daemon 子命令的实现
//!
//! 常驻进程：持有 AgentRuntime + SQLite + 工具注册表，是唯一的状态权威。
//! TUI（wem）和桌面端（Electron）都是它的客户端，通过 WebSocket 连接。
//! 生命周期分两种：手动启动（默认，常驻直到被 kill）；被前端拉起
//! （--managed，客户端全断且空闲满 60 秒后自动退出，不留孤儿进程）。

/// 启动 daemon 服务（阻塞常驻）。参数由 wem 主入口解析后传入。
pub async fn run_daemon(
    host: &str,
    port: u16,
    managed: bool,
) -> Result<(), std::io::Error> {
    crate::logging::init();
    let ctx = crate::init::init().await;
    // wem.json 变更自动热重载（providers/hooks 下一轮 turn 生效，无感）
    crate::config_watcher::spawn(ctx.agent_state.clone());
    let addr = format!("{host}:{port}");
    crate::server::run_server(&addr, ctx, managed).await
}
