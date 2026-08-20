//! Daemon 进程管理：探活 + 自动拉起
//!
//! TUI 客户端启动时调用 ensure_daemon 确保服务端（wem-daemon 二进制）在跑。
//! daemon 不随客户端立即退出（关 TUI 后桌面端仍可用）；本进程拉起时带
//! --managed，daemon 在客户端全断且空闲满 60 秒后自动退出，不留孤儿。

/// 探活：TCP 能否连上本地端口（能连上 = daemon 在监听）。
pub async fn is_daemon_running(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok()
}

/// 确保 daemon 在跑：探活失败则 spawn 自己（daemon 子命令 = 同一份 exe 的
/// 服务模式），轮询等 ready。拉起带 --managed（客户端全断且空闲满 60 秒
/// 自动退休，不留孤儿）。
pub async fn ensure_daemon(port: u16) -> Result<(), String> {
    if is_daemon_running(port).await {
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| format!("找不到当前可执行文件: {e}"))?;

    std::process::Command::new(&exe)
        .args(["daemon", "--port", &port.to_string(), "--managed"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("拉起 daemon 失败 ({exe:?}): {e}"))?;

    // 轮询等 ready（最多 10 秒）
    for _ in 0..100 {
        if is_daemon_running(port).await {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(format!("daemon 启动超时（端口 {port} 未就绪）"))
}
