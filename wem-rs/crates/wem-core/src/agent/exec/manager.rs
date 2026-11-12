//! ExecManager — 持久进程注册表（跨工具调用存活）
//!
//! 由 ExecutionResources 持有并注入 AgentLoop；
//! process_id → 进程 映射（上限 MAX_PROCESSES）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::process::ExecProcess;
use crate::agent::tasks::{TaskKind, TaskRegistry, TaskSpawn, TaskStatus};

/// 并发存活进程上限
const MAX_PROCESSES: usize = 64;

/// pid → 进程（退出 watcher 由登记表 CAS 防护，无需持有句柄 abort）
type ProcessTable = HashMap<u64, Arc<ExecProcess>>;

/// 进程管理器：跨工具调用存活的进程注册表。
/// 登记与完成通知走统一任务表（agent::tasks）——持久进程由此有了完成通知。
pub struct ExecManager {
    /// 进程 + 各自的退出 watcher 句柄（remove 终止时 abort，防幽灵通知）
    processes: Mutex<ProcessTable>,
    next_id: AtomicU64,
    max: usize,
    registry: Arc<TaskRegistry>,
}

impl ExecManager {
    pub fn new(registry: Arc<TaskRegistry>) -> Self {
        Self {
            processes: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            max: MAX_PROCESSES,
            registry,
        }
    }

    /// 起新进程并注册（统一任务表出生登记 + 退出 watcher 发完成通知）。
    /// 超上限时拒绝。
    pub async fn spawn(
        self: &Arc<Self>,
        agent_id: &str,
        command: &str,
        workdir: Option<&Path>,
    ) -> Result<u64, String> {
        self.reap_exited();
        {
            let procs = self.processes.lock().unwrap_or_else(|e| e.into_inner()); // 锁毒化不放大：恢复数据继续
            if procs.len() >= self.max {
                return Err(format!(
                    "并发进程已达上限 {}（可先终止部分进程再重试）",
                    self.max
                ));
            }
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let process = ExecProcess::spawn(id, command, workdir).await?;

        // 出生通道：登记 id = pid 字符串（task_output/task_terminate 的
        // 句柄即 pid，不用翻译）；输出源 = 内存缓冲快照
        let exec_mgr = Arc::clone(self);
        let guard = self.registry.clone().spawn_with_id(
            &id.to_string(),
            TaskSpawn {
                agent_id: agent_id.to_string(),
                kind: TaskKind::process(),
                name: String::new(),
                summary: command.to_string(),
                progress: None,
                state_ref: None,
                output: Some(std::sync::Arc::new(move |_task_id: &str| {
                    std::sync::Arc::new(crate::agent::tasks::output_sources::ProcessOutput::new(
                        exec_mgr.clone(),
                        id,
                    ))
                })),
                stop: Some(std::sync::Arc::new(
                    crate::agent::tasks::output_sources::ProcessStop::new(Arc::clone(self), id),
                )),
            },
        );
        // 退出 watcher：自然退出报 finish。用户先 remove 的话 Cancelled 已
        // 落定，这里的 Done 被 CAS 拒绝、不发幽灵通知——防护在登记表数据层
        let proc = Arc::clone(&process);
        let command = command.to_string();
        let pid = id;
        tokio::spawn(async move {
            while !proc.has_exited() {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            let exit = proc.exit_code();
            guard.finish(
                TaskStatus::Done { exit },
                format!(
                    "Process {pid} finished (exit {}): {command}
Use task_output to read its final output.",
                    exit.map(|c| c.to_string())
                        .unwrap_or_else(|| "unknown".into()),
                ),
            );
        });
        self.processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, process);
        Ok(id)
    }

    /// 按 id 取进程
    pub fn get(&self, id: u64) -> Option<Arc<ExecProcess>> {
        self.processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
    }

    /// 移除并终止进程：登记表落定 Cancelled（CAS——随后的退出 watcher
    /// 想写 Done 会被拒，不发幽灵通知）
    pub fn remove(&self, id: u64) -> bool {
        if let Some(p) = self
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
        {
            p.terminate();
            self.registry.settle(&id.to_string(), TaskStatus::Cancelled);
            true
        } else {
            false
        }
    }

    /// 清理所有已结束的进程
    pub fn reap_exited(&self) {
        let mut procs = self.processes.lock().unwrap_or_else(|e| e.into_inner());
        procs.retain(|_, p| !p.has_exited());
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
        let manager = Arc::new(ExecManager::new(Arc::new(TaskRegistry::new_for_test())));
        let pid = manager
            .spawn("main", slow_cmd(), None)
            .await
            .expect("spawn 应成功");
        let proc = manager.get(pid).expect("刚 spawn 的进程应可查");

        let out = proc.yield_output(Duration::from_millis(100)).await;
        assert_eq!(out.process_id, pid);
        assert!(out.running, "短 yield 时命令应还在跑");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let out2 = loop {
            let out = proc.yield_output(Duration::from_millis(100)).await;
            if !out.running || tokio::time::Instant::now() >= deadline {
                break out;
            }
        };
        assert!(
            out2.exit_code.is_some(),
            "命令结束后应有退出码, got: {out2:?}"
        );
        assert!(!out2.running);

        let out3 = proc.yield_output(Duration::from_millis(50)).await;
        assert!(out3.exit_code.is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_stdin_interacts_with_process() {
        let manager = Arc::new(ExecManager::new(Arc::new(TaskRegistry::new_for_test())));
        let pid = manager
            .spawn("main", "sh -c 'cat'", None)
            .await
            .expect("spawn");
        let proc = manager.get(pid).unwrap();

        let out = proc.write_stdin("hello\n").await.expect("写入 stdin");
        assert!(
            out.output.contains("hello"),
            "cat 应 echo 输入, got: {:?}",
            out.output
        );

        proc.terminate();
        assert!(proc.has_exited());
    }

    #[tokio::test]
    async fn manager_rejects_missing_process() {
        let manager = Arc::new(ExecManager::new(Arc::new(TaskRegistry::new_for_test())));
        assert!(manager.get(999).is_none());
    }
}
