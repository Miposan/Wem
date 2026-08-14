//! Daemon 进程管理：探活 + 自动拉起
//!
//! TUI 客户端启动时调用 ensure_daemon 确保服务端（`wem-daemon` 二进制）在跑。
//! daemon 是独立常驻进程，不随客户端退出（关 TUI 后桌面端仍可用）。

/// 探活：TCP 能否连上本地端口（能连上 = daemon 在监听）。
pub async fn is_daemon_running(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok()
}

/// 确保 daemon 在跑：探活失败则 spawn 同目录的 `wem-daemon` 子进程，轮询等 ready。
/// daemon 是独立常驻进程，不随 CLI 退出（关 CLI 后桌面端仍可用）。
pub async fn ensure_daemon(port: u16) -> Result<(), String> {
    if is_daemon_running(port).await {
        return Ok(());
    }
    // 与 wem 二进制同目录找 wem-daemon（cargo build 输出到同一 target/debug|release）
    let exe = std::env::current_exe().map_err(|e| format!("找不到当前可执行文件: {e}"))?;
    let dir = exe.parent().ok_or_else(|| "无法确定可执行文件目录".to_string())?;
    let daemon = dir.join(format!("wem-daemon{}", std::env::consts::EXE_SUFFIX));

    std::process::Command::new(&daemon)
        .args(["--port", &port.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("拉起 daemon 失败 ({daemon:?}): {e}"))?;

    // 轮询等 ready（最多 10 秒）
    for _ in 0..100 {
        if is_daemon_running(port).await {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(format!("daemon 启动超时（端口 {port} 未就绪）"))
}
