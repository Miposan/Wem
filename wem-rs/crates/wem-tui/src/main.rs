//! wem 二进制入口 — CLI 定义 + 命令分发（终端客户端 / 服务模式同一份 exe）
//!
//! 默认是终端客户端（TUI）：只读 config（端口/配色/默认模型名），确保后台
//! 在跑（不在就 spawn 自己加 daemon 子命令），然后 WS 连上去进界面。
//! 不初始化任何服务端组件（provider/tools/MCP）——那是服务模式的事。
//!
//! 用法：wem [-C <dir>]                      终端客户端
//!       wem daemon [--host H] [--port P] [--managed]   服务模式（常驻后台）
//!
//! 工作目录是项目的锚点（对齐 Codex -C/--cd）：会话归属、列表过滤、接续校验都基于它。

mod process;

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use wem_tui::daemon_api::DaemonApi;

#[derive(Parser)]
#[command(name = "wem", about = "Wem — 终端客户端 + 常驻后台（daemon 子命令）")]
struct Args {
    /// 指定工作目录（项目锚点：会话归属/列表过滤基于它）
    #[arg(short = 'C', long = "cd", value_name = "DIR")]
    cd: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 服务模式：常驻后台（HTTP/WS），终端与桌面端的共用内核
    Daemon {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 6809)]
        port: u16,
        /// 被前端拉起的模式：客户端全断且空闲满 60 秒自动退出（手动启动不带）
        #[arg(long)]
        managed: bool,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    match args.command {
        Some(Command::Daemon { host, port, managed }) => {
            wem_daemon::daemon_main::run_daemon(&host, port, managed).await?
        }
        None => run_tui(args.cd).await?,
    }
    Ok(())
}

/// 终端客户端主流程：确保后台在跑 → 连接 → 进 TUI 主循环
async fn run_tui(cd: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    // 连接端口：WEM_PORT 覆盖，否则默认。TUI 不读 wem.json——那是 daemon 的
    // 配置（providers/hooks）；客户端只管连接参数（协议常量 DEFAULT_PORT）
    let port = std::env::var("WEM_PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(wem_protocol::config::DEFAULT_PORT);

    // 工作目录：-C/--cd 指定（相对路径以 current_dir 解析），缺省 current_dir。
    // 统一 canonicalize + 去 Windows UNC 前缀——保证与 DB 的 workspace 字符串可比。
    let working_dir = match cd {
        Some(p) => {
            let abs = if p.is_absolute() { p } else { std::env::current_dir()?.join(p) };
            if !abs.is_dir() {
                eprintln!("工作目录不存在: {}", abs.display());
                std::process::exit(1);
            }
            wem_protocol::project::normalize_workspace(&abs)
        }
        None => std::env::current_dir()?,
    };

    // 确保后台在跑（不在就 spawn 自己的 daemon 子模式拉起）
    if let Err(e) = process::ensure_daemon(port).await {
        eprintln!("{e}");
        std::process::exit(1);
    }

    // TUI 配色：主题是客户端自己的偏好（tui-state.json），不进 wem.json
    let tui_state = wem_tui::load_theme_preference();
    if !tui_state.is_empty() {
        wem_tui::ui::theme::set(wem_tui::ui::theme::Theme::from_name(&tui_state));
    }

    // WS 连 daemon（多端共享同一份 agent 状态）。URL 带连接钥匙——
    // daemon 握手时校验，防止浏览器网页直连本机端口借 agent 执行命令
    let token = wem_protocol::auth::read_token();
    let ws_url = format!("ws://127.0.0.1:{port}/ws?token={token}");
    let client: Arc<dyn DaemonApi> = match wem_tui::ws_client::AgentClient::connect(&ws_url).await {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("连 daemon 失败 ({ws_url}): {e}");
            std::process::exit(1);
        }
    };

    // 版本对比：daemon 是常驻进程，改完代码不重启就会连上旧版——提前点破
    if let Ok(v) = client.server_version().await
        && v != wem_protocol::GIT_VERSION {
        eprintln!(
            "⚠ daemon 版本 {v} 与客户端 {} 不一致（旧 daemon 没重启），\
             建议 taskkill /IM wem.exe /F 后重开",
            wem_protocol::GIT_VERSION
        );
    }

    // 进入终端 UI 主循环（阻塞直到用户退出）
    wem_tui::run(client, String::new(), working_dir).await?;
    Ok(())
}
