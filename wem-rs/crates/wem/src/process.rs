//! Daemon 进程管理：健康探测、自动拉起与启动失败诊断。

use std::time::{Duration, Instant};

const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(10);
const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DaemonProbe {
    Running,
    NotListening,
    Unhealthy,
}

async fn probe_daemon(port: u16) -> DaemonProbe {
    let Ok(result) = tokio::time::timeout(HEALTH_TIMEOUT, health_request(port)).await else {
        return DaemonProbe::Unhealthy;
    };
    result
}

async fn health_request(port: u16) -> DaemonProbe {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = match tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
        Ok(stream) => stream,
        Err(_) => return DaemonProbe::NotListening,
    };

    let request = format!(
        "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).await.is_err() {
        return DaemonProbe::Unhealthy;
    }

    let mut response = Vec::new();
    if stream.read_to_end(&mut response).await.is_err() {
        return DaemonProbe::Unhealthy;
    }
    if is_health_response(&String::from_utf8_lossy(&response)) {
        DaemonProbe::Running
    } else {
        DaemonProbe::Unhealthy
    }
}

fn is_health_response(response: &str) -> bool {
    response.starts_with("HTTP/1.1 200") && response.contains("\"status\":\"ok\"")
}

fn unhealthy_port_error(port: u16) -> String {
    format!(
        "端口 127.0.0.1:{port} 已被占用，但健康检查失败；可能存在残留 daemon 或子进程。\
         请清理占用进程，或临时设置 WEM_PORT 使用其他端口"
    )
}

/// 确保 daemon 在跑：未监听时拉起；端口被异常占用时快速失败。
///
/// 拉起时必须避免 daemon 继承客户端 stdin/stdout，并在 Windows 下使用独立控制台，
/// 防止后台服务的 Ctrl+C 处理影响终端客户端。
pub async fn ensure_daemon(port: u16) -> Result<(), String> {
    match probe_daemon(port).await {
        DaemonProbe::Running => return Ok(()),
        DaemonProbe::Unhealthy => return Err(unhealthy_port_error(port)),
        DaemonProbe::NotListening => {}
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
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("拉起 daemon 失败 ({exe:?}): {e}"))?;
    let deadline = Instant::now() + DAEMON_START_TIMEOUT;

    loop {
        match probe_daemon(port).await {
            DaemonProbe::Running => return Ok(()),
            // 新进程启动早期端口尚未绑定，继续等。
            DaemonProbe::NotListening => {}
            // 可能是 DB 初始化期间尚未就绪，也可能是绑定/启动失败；继续观察到截止时间。
            DaemonProbe::Unhealthy => {}
        }

        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("daemon 启动后退出（{status}），端口 {port} 未就绪"));
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "daemon 启动超时（{:.0}s），端口 {port} 未就绪",
                DAEMON_START_TIMEOUT.as_secs_f64()
            ));
        }

        tokio::time::sleep(READY_POLL_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_exact_health_response() {
        assert!(is_health_response(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"status\":\"ok\"}"
        ));
    }

    #[tokio::test]
    async fn unhealthy_listener_fails_fast_without_spawning_daemon() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // 模拟“端口可连接但健康检查无响应”的残留句柄。
        tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(3)).await;
        });

        let started = Instant::now();
        let error = ensure_daemon(port).await.unwrap_err();
        assert!(error.contains("健康检查失败"));
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn rejects_non_daemon_http_response() {
        assert!(!is_health_response(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html></html>"
        ));
    }
}
