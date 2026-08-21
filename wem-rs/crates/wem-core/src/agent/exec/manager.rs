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
