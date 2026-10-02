//! wem 二进制入口 — CLI 定义 + 命令分发（终端客户端 / 服务模式 / headless 同一份 exe）
//!
//! 默认是终端客户端（TUI）：只读 config（端口/配色/默认模型名），确保后台
//! 在跑（不在就 spawn 自己加 daemon 子命令），然后 WS 连上去进界面。
//! 不初始化任何服务端组件（provider/tools/MCP）——那是服务模式的事。
//!
//! 用法：wem [-C <dir>]                      终端客户端
//!       wem daemon [--host H] [--port P]              服务模式（常驻后台）
//!       wem run -p "<prompt>"                         非交互执行（脚本/CI）
//!
//! 工作目录是项目的锚点（对齐 Codex -C/--cd）：会话归属、列表过滤、接续校验都基于它。

mod headless;
mod process;

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use wem_tui::daemon_api::DaemonApi;

#[derive(Parser)]
#[command(
    name = "wem",
    version = wem_protocol::GIT_VERSION,
    about = "Wem — 终端客户端 + 常驻后台（daemon 子命令）"
)]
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
        #[arg(long, default_value_t = wem_protocol::config::DEFAULT_PORT)]
        port: u16,
    },
    /// 非交互执行：发一条指令，流式输出到 stdout，退出码反映成败（脚本/CI 用）
    Run {
        /// 要执行的指令
        #[arg(short = 'p', long = "print", value_name = "PROMPT")]
        prompt: String,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    match args.command {
        Some(Command::Daemon { host, port }) => {
            wem_daemon::daemon_main::run_daemon(&host, port).await?
        }
        Some(Command::Run { prompt }) => {
            let port = resolve_port();
            let working_dir = resolve_working_dir(args.cd)?;
            let code = headless::run_headless(prompt, port, working_dir).await;
            std::process::exit(code);
        }
        None => run_tui(args.cd).await?,
    }
    Ok(())
}

/// 连接端口：WEM_PORT 覆盖，否则协议默认值。客户端只管连接参数
///（TUI 不读 wem.json——那是 daemon 的配置：providers/hooks）
fn resolve_port() -> u16 {
    std::env::var("WEM_PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(wem_protocol::config::DEFAULT_PORT)
}

/// 工作目录：-C/--cd 指定（相对路径以 current_dir 解析），缺省 current_dir。
/// 统一 canonicalize + 去 Windows UNC 前缀——保证与 DB 的 workspace 字符串可比
fn resolve_working_dir(cd: Option<PathBuf>) -> Result<PathBuf, Box<dyn std::error::Error>> {
    match cd {
        Some(p) => {
            let abs = if p.is_absolute() {
                p
            } else {
                std::env::current_dir()?.join(p)
            };
            if !abs.is_dir() {
                eprintln!("工作目录不存在: {}", abs.display());
                std::process::exit(1);
            }
            Ok(wem_protocol::project::normalize_workspace(&abs))
        }
        None => Ok(std::env::current_dir()?),
    }
}

/// 终端客户端主流程：确保后台在跑 → 连接 → 进 TUI 主循环
async fn run_tui(cd: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let port = resolve_port();
    let working_dir = resolve_working_dir(cd)?;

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

    // WS 连 daemon（多端共享同一份 agent 状态；daemon 回环绑定即访问边界）
    let ws_url = format!("ws://127.0.0.1:{port}/ws");
    let client: Arc<dyn DaemonApi> = match wem_tui::ws_client::AgentClient::connect(&ws_url).await {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("连 daemon 失败 ({ws_url}): {e}");
            std::process::exit(1);
        }
    };

    // 版本对比：daemon 是常驻进程，改完代码不重启就会连上旧版——提前点破
    if let Ok(v) = client.server_version().await
        && v != wem_protocol::GIT_VERSION
    {
        eprintln!(
            "⚠ daemon 版本 {v} 与客户端 {} 不一致（旧 daemon 没重启），\
             建议 taskkill /IM wem.exe /F 后重开",
            wem_protocol::GIT_VERSION
        );
    }

    // 默认模型：从 daemon 配置读（header / 欢迎卡 / /model 的显示源——
    // 此前传空串，模型芯片与「当前」标记整个会话是空的）
    let model = client
        .read_agent_settings()
        .await
        .ok()
        .and_then(|v| {
            v.get("default_model")
                .and_then(|m| m.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default();

    // 进入终端 UI 主循环（阻塞直到用户退出）
    wem_tui::run(client, model, working_dir).await?;
    Ok(())
}
