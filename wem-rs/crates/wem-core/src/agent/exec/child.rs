//! ProcChild — 跨平台子进程句柄（Unix PTY / Windows 管道）
//!
//! 统一抽象：Unix 用 portable_pty（成熟可靠），Windows 用 std::process（管道）。
//!
//! 【为什么 Windows 不用 ConPTY】实测 portable-pty 的 ConPTY 有三个致命问题：
//! 1. 子进程退出后输出 pipe 不返回 EOF（读线程永远阻塞，running 恒为 true）
//! 2. 初始化产生 DSR 噪音
//! 3. master 提前 drop 关闭 ConPTY，生命周期脆弱

#[cfg(not(target_os = "windows"))]
use portable_pty::{Child as PtyChild};

/// 统一子进程句柄
pub(crate) enum ProcChild {
    #[cfg(not(target_os = "windows"))]
    Pty(Box<dyn PtyChild + Send + Sync>),
    #[cfg(target_os = "windows")]
    Std(std::process::Child),
}

impl ProcChild {
    /// 尝试取退出码（进程未退出返回 None）
    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
        match self {
            #[cfg(not(target_os = "windows"))]
            ProcChild::Pty(c) => Ok(c.try_wait()?.map(|s| s.exit_code() as i32)),
            #[cfg(target_os = "windows")]
            ProcChild::Std(c) => Ok(c.try_wait()?.and_then(|s| s.code())),
        }
    }

    /// 终止整棵进程树（含孙进程，避免管道泄漏）
    pub(crate) fn kill_tree(&mut self) -> std::io::Result<()> {
        match self {
            #[cfg(not(target_os = "windows"))]
            ProcChild::Pty(c) => {
                // sh 经 setsid() 成为进程组 leader，kill -9 -pid 杀整个进程组
                if let Some(pid) = c.process_id() {
                    let _ = std::process::Command::new("kill")
                        .args(["-9", &format!("-{pid}")])
                        .status();
                }
                c.kill()
            }
            #[cfg(target_os = "windows")]
            ProcChild::Std(c) => {
                let pid = c.id();
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .status();
                c.kill()
            }
        }
    }
}

/// 进程输出流 EOF 后收退出码：短重试避免句柄 signal 延迟。
pub(crate) fn collect_exit_code(
    child: &std::sync::Arc<std::sync::Mutex<Option<ProcChild>>>,
) -> Option<i32> {
    for _ in 0..10 {
        if let Some(code) = child
            .lock()
            .unwrap_or_else(|e| e.into_inner()) // 锁毒化不放大：恢复数据继续
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
        {
            return Some(code);
        }
        std::thread::sleep(tokio::time::Duration::from_millis(20));
    }
    None
}
