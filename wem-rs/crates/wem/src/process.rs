//! Daemon 进程管理：探活 + 自动拉起
//!
//! 客户端模式（以及 headless 模式）启动时调用 ensure_daemon，确保服务端
//! （`wem daemon` 子命令）在跑。
//! daemon 的生命周期由客户端驱动：客户端间断开时它短暂留守（复用秒连），
//! 全部断开连续 10 秒后自动退休（正在跑的任务不阻止——没人消费就停）——
//! 下次启动重新拉起。

/// 探活：TCP 能否连上本地端口（能连上 = daemon 在监听）。
pub async fn is_daemon_running(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
}

/// 确保 daemon 在跑：探活失败则 spawn 自己（daemon 子命令 = 同一份 exe 的
/// 服务模式），轮询等 ready。
pub async fn ensure_daemon(port: u16) -> Result<(), String> {
    if is_daemon_running(port).await {
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| format!("找不到当前可执行文件: {e}"))?;

    std::process::Command::new(&exe)
        .args(["daemon", "--port", &port.to_string()])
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
