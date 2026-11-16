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

/// 进程表：存活进程 + 已预留但还没起完的配额。
///
/// 上限判定与配额登记在同一把锁里完成——先占配额再起进程（起进程是异步的，
/// 只在最后一步落表）。否则「判定」和「插入」之间会漏并发：两个 spawn 同时
/// 看到 63 个就都通过，上限被越过。起进程失败时把配额还回去。
#[derive(Default)]
struct ProcessTable {
    /// pid → 进程（退出 watcher 由登记表 CAS 防护，无需持有句柄 abort）
    live: HashMap<u64, Arc<ExecProcess>>,
    /// 已通过上限判定、尚未落表的进程数
    reserved: usize,
}

/// 进程管理器：跨工具调用存活的进程注册表。
/// 登记与完成通知走统一任务表（agent::tasks）——持久进程由此有了完成通知。
pub struct ExecManager {
    /// 进程与配额（见 ProcessTable）
    processes: Mutex<ProcessTable>,
    next_id: AtomicU64,
    max: usize,
    registry: Arc<TaskRegistry>,
}

impl ExecManager {
    pub fn new(registry: Arc<TaskRegistry>) -> Self {
        Self::with_limit(registry, MAX_PROCESSES)
    }

    fn with_limit(registry: Arc<TaskRegistry>, max: usize) -> Self {
        Self {
            processes: Mutex::new(ProcessTable::default()),
            next_id: AtomicU64::new(1),
            max,
            registry,
        }
    }

    fn table(&self) -> std::sync::MutexGuard<'_, ProcessTable> {
        // 锁毒化不放大：恢复数据继续
        self.processes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 占一个进程配额：上限判定与登记在同一临界区
    fn reserve(&self) -> Result<(), String> {
        let mut table = self.table();
        if table.live.len() + table.reserved >= self.max {
            return Err(format!(
                "并发进程已达上限 {}（可先终止部分进程再重试）",
                self.max
            ));
        }
        table.reserved += 1;
        Ok(())
    }

    /// 还配额（起进程失败时；成功路径由 publish 一并结清）
    fn release(&self) {
        let mut table = self.table();
        table.reserved = table.reserved.saturating_sub(1);
    }

    /// 落表：进程从此可被 get / remove / reap 看见，预留配额一并结清
    fn publish(&self, id: u64, process: Arc<ExecProcess>) {
        let mut table = self.table();
        table.reserved = table.reserved.saturating_sub(1);
        table.live.insert(id, process);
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
        self.reserve()?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let process = match ExecProcess::spawn(id, command, workdir).await {
            Ok(process) => process,
            Err(e) => {
                self.release();
                return Err(e);
            }
        };
        // 先落表再登记：进程一起就能被 get / remove 看见，不存在「已启动但查不到」的窗口
        self.publish(id, Arc::clone(&process));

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
        Ok(id)
    }

    /// 按 id 取进程
    pub fn get(&self, id: u64) -> Option<Arc<ExecProcess>> {
        self.table().live.get(&id).cloned()
    }

    /// 移除并终止进程：登记表落定 Cancelled（CAS——随后的退出 watcher
    /// 想写 Done 会被拒，不发幽灵通知）
    pub fn remove(&self, id: u64) -> bool {
        // 先出表、放锁，再杀进程并落定：terminate 会走 kill/taskkill 子进程，
        // 不该把它压在进程表的锁里（spawn / task_output 都要用这把锁）
        let Some(process) = self.table().live.remove(&id) else {
            return false;
        };
        process.terminate();
        self.registry.settle(&id.to_string(), TaskStatus::Cancelled);
        true
    }

    /// 清理所有已结束的进程
    pub fn reap_exited(&self) {
        self.table().live.retain(|_, p| !p.has_exited());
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

    /// 上限判定与配额登记在同一临界区：并发 spawn 不会越过上限
    #[tokio::test]
    async fn concurrent_spawns_never_exceed_limit() {
        let manager = Arc::new(ExecManager::with_limit(
            Arc::new(TaskRegistry::new_for_test()),
            2,
        ));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let manager = Arc::clone(&manager);
            handles.push(tokio::spawn(async move {
                manager.spawn("main", slow_cmd(), None).await
            }));
        }
        let mut accepted = Vec::new();
        let mut rejected = 0;
        for handle in handles {
            match handle.await.expect("spawn 任务不 panic") {
                Ok(pid) => accepted.push(pid),
                Err(_) => rejected += 1,
            }
        }
        assert_eq!(accepted.len(), 2, "只有上限内的两个能通过");
        assert_eq!(rejected, 6);
        assert_eq!(manager.table().live.len(), 2);
        assert_eq!(manager.table().reserved, 0, "配额应全部结清");

        // 配额没有泄漏：全部终止后还能再起
        for pid in accepted {
            assert!(manager.remove(pid));
        }
        let pid = manager
            .spawn("main", slow_cmd(), None)
            .await
            .expect("配额已随进程出表释放");
        assert!(manager.remove(pid));
    }

    /// 起进程失败要还配额：否则失败几次之后进程表就再也起不了新进程
    #[test]
    fn failed_spawn_returns_its_reservation() {
        let manager = ExecManager::with_limit(Arc::new(TaskRegistry::new_for_test()), 1);
        manager.reserve().expect("第一个配额");
        assert!(manager.reserve().is_err(), "上限 1 时第二个应被拒");
        manager.release();
        manager.reserve().expect("还回来的配额可以再用");
    }
}
