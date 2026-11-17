//! Daemon 进程管理：探活 + 自动拉起
//!
//! 客户端模式（以及 headless 模式）启动时调用 ensure_daemon，确保服务端
//! （`wem daemon` 子命令）在跑。
//! daemon 的生命周期由客户端驱动：客户端间断开时它短暂留守（复用秒连），
//! 全部断开连续 10 秒后自动退休（正在跑的任务不阻止——没人消费就停）——
//! 下次启动重新拉起。

/// 探活：TCP 能否连上本地端口（能连上 = daemon 在监听）。
pub async fn is_daemon_running(port: u16) -> bool {
    tokio::time::timeout(std::time::Duration::from_secs(3), async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let Ok(mut stream) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else {
            return false;
        };
        let request = format!(
            "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        if stream.write_all(request.as_bytes()).await.is_err() {
            return false;
        }
        let mut response = Vec::new();
        if stream.read_to_end(&mut response).await.is_err() {
            return false;
        }
        let text = String::from_utf8_lossy(&response);
        text.starts_with("HTTP/1.1 200") && text.contains("\"status\":\"ok\"")
    })
    .await
    .unwrap_or(false)
}

/// 确保 daemon 在跑：探活失败则 spawn 自己（daemon 子命令 = 同一份 exe 的
/// 服务模式），轮询等 ready。
///
/// 拉起时有两件事必须做，否则 daemon 会和客户端的终端纠缠在一起：
///
/// - **不继承标准输入**。daemon 是后台服务，不该和客户端抢同一个键盘。
/// - **给它自己的控制台**（Windows 用 CREATE_NO_WINDOW）。Windows 的控制台输入
///   模式是整个控制台共享的，不是每个进程一份。daemon 若挂在客户端的控制台上，
///   它拉起的 `cmd` / `powershell` 只要有一个把「处理输入」打开，客户端那边按
///   Ctrl+C 就不再是按键，而是控制台事件——事件会广播给控制台上的所有进程，
///   客户端当场被杀（实测退出码 0xC000013A，STATUS_CONTROL_C_EXIT）。给它单独
///   的控制台，两边就没有共享状态可言。
pub async fn ensure_daemon(port: u16) -> Result<(), String> {
    if is_daemon_running(port).await {
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| format!("找不到当前可执行文件: {e}"))?;

    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["daemon", "--port", &port.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// 不继承客户端的控制台，另开一个没有窗口的控制台
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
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
