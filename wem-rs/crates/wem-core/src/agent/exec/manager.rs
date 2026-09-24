//! ExecManager — 持久进程注册表（跨工具调用存活）
//!
//! 由 AgentLoop 持有，注入每个 crate::agent::tools::ToolContext；
//! process_id → 进程 映射（上限 MAX_PROCESSES）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::process::ExecProcess;

/// 并发存活进程上限
const MAX_PROCESSES: usize = 64;

/// 进程管理器：跨工具调用存活的进程注册表。
pub struct ExecManager {
    processes: Mutex<HashMap<u64, Arc<ExecProcess>>>,
    next_id: AtomicU64,
    max: usize,
}

impl ExecManager {
    pub fn new() -> Self {
        Self {
            processes: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            max: MAX_PROCESSES,
        }
    }

    /// 起新进程并注册。超上限时拒绝。
    pub async fn spawn(&self, command: &str, workdir: Option<&Path>) -> Result<u64, String> {
        self.reap_exited();
        {
            let procs = self.processes.lock().unwrap_or_else(|e| e.into_inner()); // 锁毒化不放大：恢复数据继续
            if procs.len() >= self.max {
                return Err(format!("并发进程已达上限 {}（可先终止部分进程再重试）", self.max));
            }
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let process = ExecProcess::spawn(id, command, workdir).await?;
        self.processes.lock().unwrap().insert(id, Arc::clone(&process));
        Ok(id)
    }

    /// 按 id 取进程
    pub fn get(&self, id: u64) -> Option<Arc<ExecProcess>> {
        self.processes.lock().unwrap().get(&id).cloned()
    }

    /// 移除并终止进程
    pub fn remove(&self, id: u64) {
        if let Some(p) = self.processes.lock().unwrap().remove(&id) {
            p.terminate();
        }
    }

    /// 清理所有已结束的进程
    pub fn reap_exited(&self) {
        let mut procs = self.processes.lock().unwrap();
        procs.retain(|_, p| !p.has_exited());
    }
}

impl Default for ExecManager {
    fn default() -> Self {
        Self::new()
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Duration;

    /// 长命令（约 2-3 秒）：Windows 走 PowerShell 语法，Unix 走 sh
    fn slow_cmd() -> &'static str {
        if cfg!(target_os = "windows") {
            "echo hello; Start-Sleep -Seconds 2"
        } else {
            "sh -c 'echo hello; sleep 2'"
        }
    }

    #[tokio::test]
    async fn spawn_yields_then_reports_exit() {
        let manager = ExecManager::new();
        let pid = manager.spawn(slow_cmd(), None).await.expect("spawn 应成功");
        let proc = manager.get(pid).expect("刚 spawn 的进程应可查");

        let out = proc.yield_output(Duration::from_millis(100)).await;
        assert_eq!(out.process_id, pid);
        assert!(out.running, "短 yield 时命令应还在跑");

        let out2 = proc.yield_output(Duration::from_secs(10)).await;
        assert!(out2.exit_code.is_some(), "命令结束后应有退出码, got: {out2:?}");
        assert!(!out2.running);

        let out3 = proc.yield_output(Duration::from_millis(50)).await;
        assert!(out3.exit_code.is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_stdin_interacts_with_process() {
        let manager = ExecManager::new();
        let pid = manager.spawn("sh -c 'cat'", None).await.expect("spawn");
        let proc = manager.get(pid).unwrap();

        let out = proc.write_stdin("hello\n").await.expect("写入 stdin");
        assert!(out.output.contains("hello"), "cat 应 echo 输入, got: {:?}", out.output);

        proc.terminate();
        assert!(proc.has_exited());
    }

    #[tokio::test]
    async fn manager_rejects_missing_process() {
        let manager = ExecManager::new();
        assert!(manager.get(999).is_none());
    }
}
