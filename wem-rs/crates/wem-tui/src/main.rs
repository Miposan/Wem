//! wem 二进制入口（TUI 客户端）
//!
//! 纯客户端：只读 config（端口/配色/默认模型名），确保 daemon 在跑，然后 WS 连上去进 TUI。
//! 不初始化任何服务端组件（provider/tools/MCP）——那是 daemon 进程的事。

mod process;

use std::sync::Arc;

use wem_tui::tui::daemon_api::DaemonApi;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cfg = wem_protocol::config::load();
    let port = cfg.server.port;

    // 确保 daemon 在跑（不在就自动 spawn `wem-daemon` 子进程拉起）
    if let Err(e) = process::ensure_daemon(port).await {
        eprintln!("{e}");
        std::process::exit(1);
    }

    // TUI 配色方案（空 = 默认）
    if !cfg.theme.is_empty() {
        wem_tui::tui::ui::theme::set(wem_tui::tui::ui::theme::Theme::from_name(&cfg.theme));
    }

    // WS 连 daemon（多端共享同一份 agent 状态）
    let ws_url = format!("ws://127.0.0.1:{port}/ws");
    let client: Arc<dyn DaemonApi> = match wem_tui::tui::ws_client::AgentClient::connect(&ws_url).await {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("连 daemon 失败 ({ws_url}): {e}");
            std::process::exit(1);
        }
    };

    // 进入终端 UI 主循环（阻塞直到用户退出）
    wem_tui::tui::run(client, cfg.agent.default_model.clone()).await?;
    Ok(())
}
