//! wem-daemon 二进制入口（服务端进程）
//!
//! 常驻进程：持有 AgentRuntime + SQLite + 工具注册表，是唯一的状态权威。
//! TUI（wem）和桌面端（Electron）都是它的客户端，通过 WebSocket 连接。
//! 启动后阻塞常驻，直到进程被 kill。

use clap::Parser;

#[derive(Parser)]
#[command(name = "wem-daemon", about = "Wem daemon (HTTP/WS server)")]
struct Args {
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    #[arg(long, default_value_t = 6809)]
    port: u16,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    wem_daemon::logging::init();
    let ctx = wem_daemon::init::init().await;
    // wem.json 变更自动热重载（providers/hooks 下一轮 turn 生效，无感）
    wem_daemon::config_watcher::spawn(ctx.agent_state.clone());
    let addr = format!("{}:{}", args.host, args.port);
    wem_daemon::server::run_server(&addr, ctx).await?;
    Ok(())
}
