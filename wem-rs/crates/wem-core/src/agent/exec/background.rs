//! Background — 后台任务管理（shell_exec 的 run_in_background 模式）
//!
//! 长命令（构建/测试/安装）不必阻塞 loop：spawn 后立即返回 task_id，
//! 输出落盘；完成时经 notify channel 通知监听循环（广播 SystemNotice + 触发
//! 新 loop 让模型消化结果——对标 ZCode 的 task-notification 语义）。
//! 会话销毁（cancel token 触发）时后台任务一并终止，防孤儿进程。

use std::path::PathBuf;

use async_trait::async_trait;
use dashmap::DashMap;
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::sync::mpsc;

use crate::agent::tools::shell_ops::build_shell_command;
use crate::agent::tools::{Tool, ToolCategory, ToolContext, ToolResult, schema_for};

/// 已完成任务保留条数上限（防无限增长；旧任务先出）
const MAX_COMPLETED_TASKS: usize = 20;
/// 完成通知里携带的输出尾部长度
const NOTICE_TAIL_CHARS: usize = 2000;

/// 后台任务完成通知（manager → watchers 的监听循环）
pub struct TaskDone {
    pub session_id: String,
    /// 给模型的消息体（含命令、退出码、输出尾部）
    pub notice: String,
}

/// 单个后台任务的状态
#[derive(Debug, Clone)]
pub enum BackgroundStatus {
    Running,
    Completed { exit_code: Option<i32>, output_path: PathBuf },
}

impl BackgroundStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed { .. } => "completed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BackgroundTask {
    pub id: String,
    pub command: String,
    pub session_id: String,
    pub started_at: String,
    pub status: BackgroundStatus,
}

/// 后台任务管理器（daemon 全局单例；ToolRegistry 持有，watchers 经它拿通知通道）
pub struct BackgroundTaskManager {
    tasks: std::sync::Arc<DashMap<String, BackgroundTask>>,
    notify_tx: mpsc::Sender<TaskDone>,
    receiver: tokio::sync::Mutex<Option<mpsc::Receiver<TaskDone>>>,
    /// 持久登记（编队登记的哑进程一类；None = 测试态，内存自足）
    db: Option<crate::repo::Db>,
}

impl Default for BackgroundTaskManager {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundTaskManager {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel(64);
        Self {
            tasks: std::sync::Arc::new(DashMap::new()),
            notify_tx: tx,
            receiver: tokio::sync::Mutex::new(Some(rx)),
            db: None,
        }
    }

    /// 注入持久登记目标（daemon 构造期、Arc 化之前调用一次）
    pub fn set_db(&mut self, db: crate::repo::Db) {
        self.db = Some(db);
    }

    /// 按会话查登记行（编队枚举：Session::roster 用）
    pub fn list_rows_by_session(&self, session_id: &str) -> Vec<crate::repo::background_repo::BackgroundTaskRow> {
        match &self.db {
            Some(db) => crate::repo::background_repo::list_by_session(db, session_id),
            None => Vec::new(),
        }
    }

    /// 一次性交出通知接收端（daemon 启动时 spawn 的消费循环拿走）
    pub async fn take_receiver(&self) -> Option<mpsc::Receiver<TaskDone>> {
        self.receiver.lock().await.take()
    }

    /// 后台执行命令：spawn 监控 task，立即返回 task_id。
    /// 输出写 %TEMP%/wem-tools/bg-<id>.txt；完成时发通知（含输出尾部）。
    pub fn spawn(
        &self,
        command: String,
        session_id: String,
        working_dir: &std::path::Path,
        cancel: tokio_util::sync::CancellationToken,
    ) -> String {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let task_id = id.clone();
        let started_at = crate::util::now_iso();
        let mut cmd = build_shell_command(&command, working_dir);
        // kill_on_drop：会话取消时 select 分支直接丢弃 wait future（child 随之
        // drop），必须借 drop 自动 kill——否则 tokio 默认放任子进程成孤儿
        cmd.kill_on_drop(true);
        cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());

        self.tasks.insert(
            id.clone(),
            BackgroundTask {
                id: id.clone(),
                command: command.clone(),
                session_id: session_id.clone(),
                started_at: started_at.clone(),
                status: BackgroundStatus::Running,
            },
        );
        // 出生登记（编队登记：重启后全景可查，恢复时 running → interrupted）
        if let Some(db) = &self.db {
            crate::repo::background_repo::insert_running(db, &id, &session_id, &command, &started_at);
        }
        let db = self.db.clone();

        let notify_tx = self.notify_tx.clone();
        let tasks = self.tasks.clone();
        // 失败路径共用：状态落 Completed + 原因写输出文件 + 登记落定 + 返回通知体（模型需要知道）
        let fail = |tasks: &DashMap<String, BackgroundTask>,
                    db: &Option<crate::repo::Db>,
                    id: &str,
                    command: &str,
                    reason: String| {
            if let Some(mut entry) = tasks.get_mut(id) {
                entry.value_mut().status = BackgroundStatus::Completed {
                    exit_code: None,
                    output_path: output_path_for(id),
                };
            }
            if let Some(db) = db {
                crate::repo::background_repo::settle(db, id, "failed", &reason, &crate::util::now_iso());
            }
            let _ = std::fs::write(output_path_for(id), &reason);
            tracing::warn!("后台任务 {id}（{command}）失败: {reason}");
            format!("Background task failed: {command}\n\nReason:\n{reason}")
        };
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
                                let notice = fail(&tasks, &db, &id, &command, reason);
                                let _ = notify_tx.send(TaskDone { session_id, notice }).await;
                                return;
                            }
                        },
                        _ = cancel.cancelled() => {
                            // 会话已销毁/中止：任务随会话终止（kill_on_drop 杀掉
                            // 子进程），不通知（会话没了通知无处去）。
                            // 落一个说明文件，任务清单不显示空结果
                            let _ = std::fs::write(output_path_for(&id), "cancelled: session destroyed");
                            if let Some(mut entry) = tasks.get_mut(&id) {
                                entry.value_mut().status = BackgroundStatus::Completed {
                                    exit_code: None,
                                    output_path: output_path_for(&id),
                                };
                            }
                            if let Some(db) = &db {
                                crate::repo::background_repo::settle(
                                    db, &id, "cancelled", "session destroyed", &crate::util::now_iso());
                            }
                            return;
                        }
                    }
                }
                Err(e) => {
                    let notice = fail(&tasks, &db, &id, &command, format!("spawn failed: {e}"));
                    let _ = notify_tx.send(TaskDone { session_id, notice }).await;
                    return;
                }
            };

            let exit_code = output.status.code();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let path = output_path_for(&id);
            if let Err(e) = std::fs::write(&path, format!("{stdout}\n{stderr}")) {
                tracing::warn!("后台任务输出落盘失败: {e}");
            }
            if let Some(mut entry) = tasks.get_mut(&id) {
                entry.value_mut().status = BackgroundStatus::Completed { exit_code, output_path: path.clone() };
            }
            if let Some(db) = &db {
                crate::repo::background_repo::settle(
                    db, &id, "done",
                    &format!("exit {}", exit_code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into())),
                    &crate::util::now_iso());
            }
            prune_completed(&tasks);

            let tail = tail_chars(&format!("{stdout}\n{stderr}"), NOTICE_TAIL_CHARS);
            let notice = format!(
                "Background task completed (exit {}): {}\n\nOutput tail:\n{}",
                exit_code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into()),
                command,
                tail,
            );
            let _ = notify_tx.send(TaskDone { session_id, notice }).await;
        });

        task_id
    }

    /// 本会话的任务清单（running 在前，completed 按启动时间倒序）。
    /// 按会话过滤——任务登记在全局表，不过滤的话模型能看到别的会话在跑什么
    pub fn list_by_session(&self, session_id: &str) -> Vec<BackgroundTask> {
        let mut all: Vec<BackgroundTask> = self.tasks.iter()
            .filter(|e| e.value().session_id == session_id)
            .map(|e| e.value().clone())
            .collect();
        all.sort_by(|a, b| {
            let running = |t: &BackgroundTask| matches!(t.status, BackgroundStatus::Running);
            running(b)
                .cmp(&running(a))
                .then_with(|| b.started_at.cmp(&a.started_at))
        });
        all
    }
}

fn output_path_for(id: &str) -> PathBuf {
    std::env::temp_dir().join("wem-tools").join(format!("bg-{id}.txt"))
}

/// 已完成任务超出上限时淘汰最旧的（按 started_at），输出文件一并删除
/// （否则 %TEMP%/wem-tools/bg-*.txt 随任务数无限累积）
fn prune_completed(tasks: &std::sync::Arc<DashMap<String, BackgroundTask>>) {
    let mut completed: Vec<(String, String, Option<PathBuf>)> = tasks
        .iter()
        .filter_map(|e| match &e.value().status {
            BackgroundStatus::Completed { output_path, .. } => {
                Some((e.key().clone(), e.value().started_at.clone(), Some(output_path.clone())))
            }
            BackgroundStatus::Running => None,
        })
        .collect();
    if completed.len() <= MAX_COMPLETED_TASKS {
        return;
    }
    completed.sort_by(|a, b| a.1.cmp(&b.1));
    let excess = completed.len() - MAX_COMPLETED_TASKS;
    for (id, _, path) in completed.into_iter().take(excess) {
        tasks.remove(&id);
        if let Some(p) = path {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// 取字符串尾部（UTF-8 边界安全）
fn tail_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    s.chars().skip(count - max).collect()
}

// ─── background_task_list 工具 ─────────────────────────────────

pub struct BackgroundTaskList;

#[derive(Deserialize, JsonSchema)]
struct BackgroundTaskListArgs {}

#[async_trait]
impl Tool for BackgroundTaskList {
    fn name(&self) -> &str { "background_task_list" }

    fn description(&self) -> &str {
        "List background tasks (running and recently completed) with their status and output tails"
    }

    fn input_schema(&self) -> serde_json::Value { schema_for::<BackgroundTaskListArgs>() }

    fn prompt(&self) -> &str {
        "Check background tasks started with shell_exec (run_in_background).\n\
         Lists running tasks and recent completions with exit codes and output tails.\n\
         **When to use**: After starting a long command in the background, or after receiving \
         a background task completion notice, to inspect details."
    }

    fn category(&self) -> ToolCategory { ToolCategory::AgentControl }
    fn is_read_only(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, _args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let tasks = ctx.background.list_by_session(&ctx.session_id);
        if tasks.is_empty() {
            return ToolResult::ok("No background tasks.");
        }
        let mut out = String::new();
        for t in tasks {
            match &t.status {
                BackgroundStatus::Running => {
                    out.push_str(&format!("[{}] {} — running (started {})\n", t.id, t.command, t.started_at));
                }
                BackgroundStatus::Completed { exit_code, output_path } => {
                    let tail = std::fs::read_to_string(output_path)
                        .map(|s| tail_chars(&s, NOTICE_TAIL_CHARS))
                        .unwrap_or_else(|_| "(output unavailable)".into());
                    out.push_str(&format!(
                        "[{}] {} — completed, exit {}\nOutput tail:\n{}\n\n",
                        t.id,
                        t.command,
                        exit_code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into()),
                        tail,
                    ));
                }
            }
        }
        ToolResult::ok(out.trim_end().to_string())
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_chars_takes_end_multibyte_safe() {
        assert_eq!(tail_chars("abc", 5), "abc");
        let s = "αβγδε".repeat(10);
        let tail = tail_chars(&s, 3);
        assert_eq!(tail.chars().count(), 3);
        assert!(s.ends_with(&tail));
    }

    #[test]
    fn prune_keeps_recent_completed() {
        let tasks = std::sync::Arc::new(DashMap::new());
        for i in 0..(MAX_COMPLETED_TASKS + 5) {
            tasks.insert(
                format!("t{i:02}"),
                BackgroundTask {
                    id: format!("t{i:02}"),
                    command: "x".into(),
                    session_id: "r".into(),
                    started_at: format!("2026-01-01T00:00:{i:02}"),
                    status: BackgroundStatus::Completed {
                        exit_code: Some(0),
                        output_path: PathBuf::from("x"),
                    },
                },
            );
        }
        prune_completed(&tasks);
        assert_eq!(tasks.len(), MAX_COMPLETED_TASKS);
        // 最旧的被淘汰，最新一批保留
        assert!(tasks.get("t00").is_none());
        assert!(tasks.get("t24").is_some());
    }

    #[tokio::test]
    async fn spawn_completes_and_notifies() {
        let mgr = BackgroundTaskManager::new();
        let mut rx = mgr.take_receiver().await.unwrap();
        let cmd = if cfg!(target_os = "windows") { "Write-Output ok" } else { "echo ok" };
        let id = mgr.spawn(
            cmd.to_string(),
            "session-1".into(),
            &std::env::temp_dir(),
            tokio_util::sync::CancellationToken::new(),
        );

        let done = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("timed out waiting for completion")
            .expect("channel closed");
        assert_eq!(done.session_id, "session-1");
        assert!(done.notice.contains("Background task completed"), "notice: {}", done.notice);
        assert!(done.notice.contains("ok"), "notice: {}", done.notice);

        let tasks = mgr.list_by_session("session-1");
        let t = tasks.iter().find(|t| t.id == id).expect("task listed");
        assert!(matches!(t.status, BackgroundStatus::Completed { exit_code: Some(0), .. }), "status = {:?}", t.status);
    }
}
