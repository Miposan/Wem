//! Exec — 持久进程执行（任务环境化）
//!
//! 给 agent 提供能"活着"的进程：
//! - `exec_command` 用 PTY/管道起进程，跨工具调用存活
//! - `write_stdin` 向运行中的进程写输入 / 轮询新输出
//! - [`ExecManager`] 持 `process_id → 进程` 映射（上限 [`MAX_PROCESSES`]）
//!
//! 子模块：
//! - [`child`] — 跨平台子进程抽象（Unix PTY / Windows 管道）
//! - [`process`] — [`ExecProcess`] 进程生命周期 + [`ProcessOutput`]
//! - [`output_log`] — 输出缓冲（带容量上限 + 增量读取）

mod child;
mod output_log;
mod process;

pub use process::{ExecProcess, ProcessOutput};

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// 并发存活进程上限
const MAX_PROCESSES: usize = 64;

/// 进程管理器：跨工具调用存活的进程注册表。
/// 由 AgentLoop 持有，注入每个 [`crate::agent::tools::ToolContext`]。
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
            let procs = self.processes.lock().unwrap();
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

// ─── 测试 ──────────────────────────────────────────────────

#[cfg(test)]
mod tests;
