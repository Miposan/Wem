//! Wem Kernel — CLI 入口（二进制名 `wem-kernel`）
//!
//! Wem 的运行时模型是「daemon 常驻 + 多客户端连接」：
//! - daemon（`serve`）持有 AgentRuntime + SQLite + 工具注册表，是唯一的状态权威
//! - CLI / 桌面端 / 移动端都是「薄客户端」，通过 WebSocket 连 daemon
//!
//! 因此本文件只做两件事：
//! 1. `serve` — 启动 daemon（HTTP/WS 服务，阻塞常驻）
//! 2. `chat` — 确保 daemon 在跑，然后启动交互式终端 UI（默认命令）
//!
//! 初始化逻辑（config → db → provider → tools → runtime）在 [`init`] 模块。

mod daemon;
mod init;
mod tui;

use std::sync::Arc;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "wem-kernel", version, about = "Wem knowledge engine")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// 启动 daemon（HTTP/WS 服务进程）。Electron、CLI、移动端都连这个。
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 6809)]
        port: u16,
    },
    /// 启动交互式终端 UI（默认）。自动确保 daemon 在跑，然后 WS 连上去。
    Chat,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let command = Cli::parse().command.unwrap_or(Commands::Chat);

    // 初始化全部组件（config / db / provider / tools / runtime / store）
    let ctx = init::init().await;

    match command {
        Commands::Serve { host, port } => {
            let addr = format!("{host}:{port}");
            let app = wem_daemon::build_app(
                ctx.agent_state,
                ctx.store.clone(),
                ctx.asset_data_root,
                &ctx.config.server.cors_origin,
            );
            println!("Wem daemon serving on {addr}");
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            // 阻塞：daemon 常驻直到进程被 kill，客户端断开不影响
            axum::serve(listener, app).await?;
        }

        Commands::Chat => {
            let port = ctx.config.server.port;

            // 确保 daemon 在跑（不在就自动 spawn `wem-kernel serve` 子进程拉起）
            // daemon 是独立进程，CLI 退出后 daemon 仍然存活（桌面端可继续用）
            if let Err(e) = daemon::ensure_daemon(port).await {
                eprintln!("{e}");
                std::process::exit(1);
            }

            // 从配置加载 TUI 配色方案（空 = 默认）
            if !ctx.config.theme.is_empty() {
                tui::ui::theme::set(tui::ui::theme::Theme::from_name(&ctx.config.theme));
            }

            // CLI 通过 WS 连 daemon（不走进程内直连，保证多端共享同一份 agent 状态）
            let ws_url = format!("ws://127.0.0.1:{port}/ws");
            let client: Arc<dyn tui::daemon_api::DaemonApi> =
                match tui::ws_client::AgentClient::connect(&ws_url).await {
                    Ok(c) => Arc::new(c),
                    Err(e) => {
                        eprintln!("连 daemon 失败 ({ws_url}): {e}");
                        std::process::exit(1);
                    }
                };

            // 进入终端 UI 主循环（阻塞直到用户退出）
            tui::run(client, ctx.default_model).await?;
        }
    }

    Ok(())
}
