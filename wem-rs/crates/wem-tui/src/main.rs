//! wem 二进制入口（TUI 客户端）
//!
//! 纯客户端：只读 config（端口/配色/默认模型名），确保 daemon 在跑，然后 WS 连上去进 TUI。
//! 不初始化任何服务端组件（provider/tools/MCP）——那是 daemon 进程的事。
//!
//! 用法：wem [-C <dir> | --cd <dir>]
//! 工作目录是项目的锚点（对齐 Codex -C/--cd）：会话归属、列表过滤、接续校验都基于它。

mod process;

use std::path::PathBuf;
use std::sync::Arc;

use wem_tui::daemon_api::DaemonApi;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cfg = wem_protocol::config::load();
    let port = cfg.server.port;

    // 工作目录：-C/--cd 指定（相对路径以 current_dir 解析），缺省 current_dir。
    // 统一 canonicalize + 去 Windows UNC 前缀——保证与 DB 的 workspace 字符串可比。
    let working_dir = match parse_cwd_arg() {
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

    // 确保 daemon 在跑（不在就自动 spawn wem-daemon 子进程拉起）
    if let Err(e) = process::ensure_daemon(port).await {
        eprintln!("{e}");
        std::process::exit(1);
    }

    // TUI 配色方案（空 = 默认）
    if !cfg.theme.is_empty() {
        wem_tui::ui::theme::set(wem_tui::ui::theme::Theme::from_name(&cfg.theme));
    }

    // WS 连 daemon（多端共享同一份 agent 状态）
    let ws_url = format!("ws://127.0.0.1:{port}/ws");
    let client: Arc<dyn DaemonApi> = match wem_tui::ws_client::AgentClient::connect(&ws_url).await {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("连 daemon 失败 ({ws_url}): {e}");
            std::process::exit(1);
        }
    };

    // 进入终端 UI 主循环（阻塞直到用户退出）
    wem_tui::run(client, cfg.agent.default_model.clone(), working_dir).await?;
    Ok(())
}

/// 解析 -C <dir> / --cd <dir> / --cd=<dir>（None = 未指定）
fn parse_cwd_arg() -> Option<PathBuf> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-C" || a == "--cd" {
            return args.get(i + 1).map(PathBuf::from);
        }
        if let Some(v) = a.strip_prefix("--cd=") {
            return Some(PathBuf::from(v));
        }
        i += 1;
    }
    None
}

