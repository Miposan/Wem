//! 终端客户端模式（默认）：确保后台在跑 → WS 连上 → 进 TUI 主循环
//!
//! 客户端不初始化任何服务端组件（provider/tools/MCP）——那是服务模式的事。

use std::path::PathBuf;
use std::sync::Arc;

use wem_tui::daemon_api::DaemonApi;

pub async fn run_tui(cd: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let port = super::env::resolve_port();
    let working_dir = super::env::resolve_working_dir(cd)?;

    // 确保后台在跑（不在就 spawn 自己的 daemon 子模式拉起）
    if let Err(e) = super::process::ensure_daemon(port).await {
        eprintln!("{e}");
        std::process::exit(1);
    }

    // TUI 配色：主题是客户端自己的偏好（tui-state.json），不进 wem.json
    let tui_state = wem_tui::load_theme_preference();
    if !tui_state.is_empty() {
        wem_tui::ui::base::theme::set(wem_tui::ui::base::theme::Theme::from_name(&tui_state));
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
