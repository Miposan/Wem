//! Background — 后台命令的执行体（shell_exec 的 run_in_background 模式）
//!
//! 出生走统一通道（TaskRegistry::spawn）：登记、任务令牌、终态防护、
//! 通知、淘汰都在登记表那边；这里只管执行——起进程、收输出、落盘、
//! 在进程结束时向 guard 报终态。长命令不必阻塞 loop：spawn 后立即返回
//! task_id，完成时经通知管线注入所属会话。

use std::path::PathBuf;

use crate::agent::tasks::{TaskKind, TaskRegistry, TaskSpawn, TaskStatus};
use crate::agent::tools::shell_ops::build_shell_command;

/// 终态登记行保留条数上限（防无限增长；最旧的先出，输出文件一并清理）
const MAX_TERMINAL_TASKS: usize = 20;
/// 完成通知里携带的输出尾部长度
const NOTICE_TAIL_CHARS: usize = 2000;

/// 后台任务管理器（daemon 全局单例；ToolRegistry 持有）。
/// 执行体 + 持久层（background_tasks 表）；状态与令牌在统一登记表
pub struct BackgroundTaskManager {
    registry: std::sync::Arc<TaskRegistry>,
    /// 持久登记（None = 测试态，内存自足）
    db: Option<crate::repo::Db>,
}

impl BackgroundTaskManager {
    pub fn new(registry: std::sync::Arc<TaskRegistry>) -> Self {
        Self { registry, db: None }
    }

    /// 注入持久登记目标（daemon 构造期、Arc 化之前调用一次）
    pub fn set_db(&mut self, db: crate::repo::Db) {
        self.db = Some(db);
    }

    /// 后台执行命令：起进程立即返回 task_id。
    /// 输出写 sessions/<sid>/agents/<agent_id>/tools/bg-<id>.txt；完成时经
    /// 通知管线送回发起 agent。终态的落定走 guard（CAS：用户先终止的话
    /// 自然完成的写被拒绝、不发通知）
    /// summary：界面上这条任务的摘要（模型给的一句话说明优先；None = 用命令串）。
    /// 执行单元条读它——「跑测试套件」比一长串 cargo 参数好认
    pub fn spawn(
        &self,
        command: String,
        summary: Option<String>,
        session_id: String,
        agent_id: String,
        working_dir: &std::path::Path,
        session_cancel: tokio_util::sync::CancellationToken,
    ) -> String {
        // 出生后 id 才有，输出源给定位闭包（读法 = 读落盘文件）
        let sid = session_id.clone();
        let owner = agent_id.clone();
        let output_owner = owner.clone();
        let task_token = tokio_util::sync::CancellationToken::new();
        let stop_token = task_token.clone();
        let guard = self.registry.clone().spawn(&session_id, TaskSpawn {
            agent_id: agent_id.clone(),
            kind: TaskKind::BackgroundCommand,
            name: String::new(),
            summary: summary.unwrap_or_else(|| command.clone()),
            output: Some(std::sync::Arc::new(move |id: &str| {
                std::sync::Arc::new(crate::agent::tasks::output_sources::FileOutput::new(
                    output_path_for(&sid, &output_owner, id),
                ))
            })),
            stop: Some(std::sync::Arc::new(
                crate::agent::tasks::output_sources::TokenStop::new(stop_token),
            )),
        });
        let out_path = output_path_for(&session_id, &owner, &guard.id);
        let started_at = crate::util::now_iso();
        if let Some(db) = &self.db {
            crate::repo::background_repo::insert_running(
                db,
                &guard.id,
                &session_id,
                &owner,
                &command,
                &started_at,
            );
        }
        let db = self.db.clone();

        let mut cmd = build_shell_command(&command, working_dir);
        // kill_on_drop：取消分支直接丢弃 wait future（child 随之 drop），
        // 必须借 drop 自动 kill——否则 tokio 默认放任子进程成孤儿
        cmd.kill_on_drop(true);
        cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let task_id = guard.id.clone();
        let registry = self.registry.clone();
        let task_id_ret = guard.id.clone();

        tokio::spawn(async move {
            let output = match cmd.spawn() {
                Ok(child) => {
                    let wait = async {
                        child.wait_with_output().await.map_err(|e| format!("wait failed: {e}"))
                    };
                    tokio::select! {
                        o = wait => match o {
                            Ok(o) => o,
                            Err(reason) => {
                                // 执行失败：输出文件留通知体，guard 落 Failed 并通知
                                let notice = format!(
                                    "Background task failed: {command}\n\nReason:\n{reason}"
                                );
                                let _ = std::fs::write(&out_path, &notice);
                                settle_db(&db, &task_id, "failed", &reason);
                                tracing::warn!("后台任务 {task_id}（{command}）失败: {reason}");
                                guard.finish(TaskStatus::Failed(reason), notice);
                                return;
                            }
                        },
                        _ = task_token.cancelled() => {
                            // 用户终止这一个：落 Cancelled，不通知
                            let _ = std::fs::write(&out_path, "terminated by user");
                            settle_db(&db, &task_id, "cancelled", "terminated by user");
                            guard.settle(TaskStatus::Cancelled);
                            return;
                        }
                        _ = session_cancel.cancelled() => {
                            // 会话销毁：任务随会话终止（kill_on_drop 杀子进程），
                            // 不通知（会话没了通知无处去）
                            let _ = std::fs::write(&out_path, "cancelled: session destroyed");
                            settle_db(&db, &task_id, "cancelled", "session destroyed");
                            guard.settle(TaskStatus::Cancelled);
                            return;
                        }
                    }
                }
                Err(e) => {
                    let reason = format!("spawn failed: {e}");
                    let notice =
                        format!("Background task failed: {command}\n\nReason:\n{reason}");
                    let _ = std::fs::write(&out_path, &notice);
                    settle_db(&db, &task_id, "failed", &reason);
                    tracing::warn!("后台任务 {task_id}（{command}）失败: {reason}");
                    guard.finish(TaskStatus::Failed(reason), notice);
                    return;
                }
            };

            let exit_code = output.status.code();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if let Err(e) = std::fs::write(&out_path, format!("{stdout}\n{stderr}")) {
                tracing::warn!("后台任务输出落盘失败: {e}");
            }
            settle_db(
                &db, &task_id, "done",
                &format!("exit {}", exit_code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into())),
            );
            // 终态行淘汰（登记行超上限删除；输出文件留在会话目录，
            // 会话销毁时随目录整体清理）
            let _ = registry.prune(&session_id, MAX_TERMINAL_TASKS);
            let tail = tail_chars(&format!("{stdout}\n{stderr}"), NOTICE_TAIL_CHARS);
            guard.finish(
                TaskStatus::Done { exit: exit_code },
                format!(
                    "Background task completed (exit {}): {}\n\nOutput tail:\n{}",
                    exit_code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into()),
                    command,
                    tail,
                ),
            );
        });

        task_id_ret
    }
}

/// 持久层落定（失败可忽略：内存登记表才是状态真源）
fn settle_db(db: &Option<crate::repo::Db>, id: &str, status: &str, outcome: &str) {
    if let Some(db) = db {
        crate::repo::background_repo::settle(db, id, status, outcome, &crate::util::now_iso());
    }
}

/// 后台任务输出落会话数据目录（与工具超大输出落盘同一处，重启后路径仍有效）
fn output_path_for(session_id: &str, agent_id: &str, id: &str) -> PathBuf {
    wem_protocol::paths::data_root()
        .join("sessions")
        .join(session_id)
        .join("agents")
        .join(agent_id)
        .join("tools")
        .join(format!("bg-{id}.txt"))
}

/// 取字符串尾部（UTF-8 边界安全）
fn tail_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    s.chars().skip(count - max).collect()
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// 出生通道视角：spawn 登记、完成落定（状态只在登记表一份）
    #[tokio::test]
    async fn spawn_registers_in_task_registry() {
        let registry = std::sync::Arc::new(TaskRegistry::new());
        let mgr = BackgroundTaskManager::new(registry.clone());
        let mut rx = registry.take_receiver().await.unwrap();
        let cmd = if cfg!(target_os = "windows") { "Write-Output ok" } else { "echo ok" };
        mgr.spawn(
            cmd.to_string(),
            None,
            "session-1".into(),
            "sub-worker".into(),
            &std::env::temp_dir(),
            tokio_util::sync::CancellationToken::new(),
        );

        // 出生即登记
        let list = registry.list("session-1");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].agent_id, "sub-worker");
        assert_eq!(list[0].kind, TaskKind::BackgroundCommand);
        assert!(matches!(list[0].status, TaskStatus::Running));

        let done = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("timed out waiting for completion")
            .expect("channel closed");
        assert_eq!(done.session_id, "session-1");
        assert_eq!(done.target_agent_id.as_deref(), Some("sub-worker"));
        assert!(done.text.contains("Background task completed"), "notice: {}", done.text);

        // 完成后落定
        let list = registry.list("session-1");
        assert!(matches!(list[0].status, TaskStatus::Done { .. }), "status = {:?}", list[0].status);
    }

    #[test]
    fn tail_chars_takes_end_multibyte_safe() {
        assert_eq!(tail_chars("abc", 5), "abc");
        let s = "αβγδε".repeat(10);
        let tail = tail_chars(&s, 3);
        assert_eq!(tail.chars().count(), 3);
        assert!(s.ends_with(&tail));
    }
}
