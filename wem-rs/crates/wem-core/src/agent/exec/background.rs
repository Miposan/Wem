//! Background — 后台命令执行体（显式后台与前台等待超时共用）
//!
//! 出生走统一通道（TaskRegistry::spawn）：登记、任务令牌、终态防护、
//! 通知、淘汰都在登记表那边；这里只管执行——起进程、收输出、落盘、
//! 在进程结束时向 guard 报终态。长命令不必阻塞 loop：spawn 后立即返回
//! task_id，完成时经通知管线注入所属会话。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

use crate::agent::tasks::{TaskGuard, TaskKind, TaskRegistry, TaskSpawn, TaskStatus};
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

/// 前台等待期的完成结果。任务在等待期内完成时直接交回工具调用，
/// 不再发后台完成通知；调用方放弃等待后，后续完成仍走通知管线。
pub struct ForegroundCompletion {
    pub status: TaskStatus,
    pub output: String,
}

/// 前台命令的任务句柄与完成通道
pub struct ForegroundTask {
    pub task_id: String,
    pub completion: oneshot::Receiver<ForegroundCompletion>,
    command: String,
    summary: Option<String>,
    session_id: String,
    agent_id: String,
    started_at: String,
    handoff: Arc<ForegroundHandoff>,
}

struct BackgroundLaunch {
    command: String,
    summary: Option<String>,
    session_id: String,
    agent_id: String,
    working_dir: std::path::PathBuf,
    session_cancel: tokio_util::sync::CancellationToken,
    foreground: Option<Arc<ForegroundHandoff>>,
}

enum HandoffState {
    Waiting(Option<oneshot::Sender<ForegroundCompletion>>),
    Completed,
    Background,
}

struct ForegroundHandoff {
    state: Mutex<HandoffState>,
}

impl ForegroundHandoff {
    fn new(sender: oneshot::Sender<ForegroundCompletion>) -> Self {
        Self {
            state: Mutex::new(HandoffState::Waiting(Some(sender))),
        }
    }

    /// 试图把结果交回前台。只有状态仍是 Waiting 时成功；这一步与
    /// promote_to_background 互斥，避免“返回后台句柄但不发通知”的竞态。
    fn complete(&self, status: TaskStatus, output: String) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let HandoffState::Waiting(sender) = &mut *state else {
            return false;
        };
        let sent = sender
            .take()
            .map(|tx| tx.send(ForegroundCompletion { status, output }).is_ok())
            .unwrap_or(false);
        if sent {
            *state = HandoffState::Completed;
        } else {
            *state = HandoffState::Background;
        }
        sent
    }

    /// 前台放弃等待，任务转后台。Completed 表示结果已经交给前台。
    fn promote(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let sender = match &mut *state {
            HandoffState::Waiting(sender) => sender.take(),
            HandoffState::Completed => return true,
            HandoffState::Background => return false,
        };
        if sender.is_some() {
            *state = HandoffState::Background;
        }
        false
    }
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
        self.launch(BackgroundLaunch {
            command,
            summary,
            session_id,
            agent_id,
            working_dir: working_dir.to_path_buf(),
            session_cancel,
            foreground: None,
        })
    }

    /// 以前台方式启动后台执行体：调用方先等 completion；超时放弃等待后，
    /// 同一条任务继续运行，完成时走统一通知管线。
    pub fn spawn_for_foreground(
        &self,
        command: String,
        summary: Option<String>,
        session_id: String,
        agent_id: String,
        working_dir: &std::path::Path,
        session_cancel: tokio_util::sync::CancellationToken,
    ) -> ForegroundTask {
        let (completion_tx, completion_rx) = oneshot::channel();
        let handoff = Arc::new(ForegroundHandoff::new(completion_tx));
        let started_at = crate::util::now_iso();
        let persisted_command = command.clone();
        let persisted_summary = summary.clone();
        let persisted_session = session_id.clone();
        let persisted_agent = agent_id.clone();
        let task_id = self.launch(BackgroundLaunch {
            command,
            summary,
            session_id,
            agent_id,
            working_dir: working_dir.to_path_buf(),
            session_cancel,
            foreground: Some(handoff.clone()),
        });
        ForegroundTask {
            task_id,
            completion: completion_rx,
            command: persisted_command,
            summary: persisted_summary,
            session_id: persisted_session,
            agent_id: persisted_agent,
            started_at,
            handoff,
        }
    }

    /// 前台等待超时后调用。返回 true 表示完成结果已经抢先交回前台；
    /// false 表示同一任务已转为后台任务并补写持久登记。
    pub fn promote_to_background(&self, task: &ForegroundTask) -> bool {
        if task.handoff.promote() {
            return true;
        }
        if let Some(db) = &self.db {
            crate::repo::background_repo::insert_running(
                db,
                &task.task_id,
                &task.session_id,
                &task.agent_id,
                task.summary.as_deref().unwrap_or(&task.command),
                &task.started_at,
            );
        }
        false
    }

    fn launch(&self, launch: BackgroundLaunch) -> String {
        let BackgroundLaunch {
            command,
            summary,
            session_id,
            agent_id,
            working_dir,
            session_cancel,
            foreground,
        } = launch;
        // 出生后 id 才有，输出源给定位闭包（读法 = 读落盘文件）
        let sid = session_id.clone();
        let owner = agent_id.clone();
        let output_owner = owner.clone();
        let task_token = tokio_util::sync::CancellationToken::new();
        let stop_token = task_token.clone();
        let summary = summary.unwrap_or_else(|| command.clone());
        let guard = self.registry.clone().spawn(
            &session_id,
            TaskSpawn {
                agent_id: agent_id.clone(),
                kind: TaskKind::background_command(),
                name: String::new(),
                summary: summary.clone(),
                progress: None,
                state_ref: None,
                output: Some(std::sync::Arc::new(move |id: &str| {
                    std::sync::Arc::new(crate::agent::tasks::output_sources::FileOutput::new(
                        output_path_for(&sid, &output_owner, id),
                    ))
                })),
                stop: Some(std::sync::Arc::new(
                    crate::agent::tasks::output_sources::TokenStop::new(stop_token),
                )),
            },
        );
        let out_path = output_path_for(&session_id, &owner, &guard.id);
        let started_at = crate::util::now_iso();
        if foreground.is_none()
            && let Some(db) = &self.db
        {
            crate::repo::background_repo::insert_running(
                db,
                &guard.id,
                &session_id,
                &owner,
                &summary,
                &started_at,
            );
        }
        let db = self.db.clone();

        let mut cmd = build_shell_command(&command, &working_dir);
        // kill_on_drop：取消分支直接丢弃 wait future（child 随之 drop），
        // 必须借 drop 自动 kill——否则 tokio 默认放任子进程成孤儿
        cmd.kill_on_drop(true);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let task_id = guard.id.clone();
        let registry = self.registry.clone();
        let task_id_ret = guard.id.clone();

        tokio::spawn(async move {
            let output = match cmd.spawn() {
                Ok(child) => {
                    let wait = async {
                        child
                            .wait_with_output()
                            .await
                            .map_err(|e| format!("wait failed: {e}"))
                    };
                    tokio::select! {
                        o = wait => match o {
                            Ok(o) => o,
                            Err(reason) => {
                                let reason_for_status = reason.clone();
                                // 执行失败：输出文件留通知体，guard 落 Failed 并通知
                                if finish_or_hand_back(TaskFinalize {
                                    guard,
                                    foreground: foreground.as_ref(),
                                    registry: &registry,
                                    session_id: &session_id,
                                    task_id: &task_id,
                                    status: TaskStatus::Failed(reason_for_status),
                                    output: format!("Background command failed: {reason}"),
                                    notice: format!(
                                    "Background task failed: {command}\n\nReason:\n{reason}"
                                    ),
                                    notify_after_waiter_drops: true,
                                }) {
                                    return;
                                }
                                insert_db(
                                    &db,
                                    &task_id,
                                    &session_id,
                                    &owner,
                                    &summary,
                                    &started_at,
                                );
                                write_output(
                                    &out_path,
                                    format!("Background task failed: {command}\n\nReason:\n{reason}"),
                                );
                                settle_db(&db, &task_id, "failed", &reason);
                                prune_background_tasks(&registry, &db, &session_id);
                                tracing::warn!("后台任务 {task_id}（{command}）失败: {reason}");
                                return;
                            }
                        },
                        _ = task_token.cancelled() => {
                            // 用户终止这一个：落 Cancelled，不通知
                            if finish_or_hand_back(TaskFinalize {
                                guard,
                                foreground: foreground.as_ref(),
                                registry: &registry,
                                session_id: &session_id,
                                task_id: &task_id,
                                status: TaskStatus::Cancelled,
                                output: "Command cancelled".to_string(),
                                notice: String::new(),
                                notify_after_waiter_drops: false,
                            }) {
                                return;
                            }
                            insert_db(
                                &db,
                                &task_id,
                                &session_id,
                                &owner,
                                &summary,
                                &started_at,
                            );
                            write_output(&out_path, "terminated by user");
                            settle_db(&db, &task_id, "cancelled", "terminated by user");
                            prune_background_tasks(&registry, &db, &session_id);
                            return;
                        }
                        _ = session_cancel.cancelled() => {
                            // 会话销毁：任务随会话终止（kill_on_drop 杀子进程），
                            // 不通知（会话没了通知无处去）
                            if finish_or_hand_back(TaskFinalize {
                                guard,
                                foreground: foreground.as_ref(),
                                registry: &registry,
                                session_id: &session_id,
                                task_id: &task_id,
                                status: TaskStatus::Cancelled,
                                output: "Command cancelled".to_string(),
                                notice: String::new(),
                                notify_after_waiter_drops: false,
                            }) {
                                return;
                            }
                            insert_db(
                                &db,
                                &task_id,
                                &session_id,
                                &owner,
                                &summary,
                                &started_at,
                            );
                            write_output(&out_path, "cancelled: session destroyed");
                            settle_db(&db, &task_id, "cancelled", "session destroyed");
                            return;
                        }
                    }
                }
                Err(e) => {
                    let reason = format!("spawn failed: {e}");
                    let reason_for_status = reason.clone();
                    if finish_or_hand_back(TaskFinalize {
                        guard,
                        foreground: foreground.as_ref(),
                        registry: &registry,
                        session_id: &session_id,
                        task_id: &task_id,
                        status: TaskStatus::Failed(reason_for_status),
                        output: format!("Background command failed: {reason}"),
                        notice: format!("Background task failed: {command}\n\nReason:\n{reason}"),
                        notify_after_waiter_drops: true,
                    }) {
                        return;
                    }
                    insert_db(&db, &task_id, &session_id, &owner, &summary, &started_at);
                    write_output(
                        &out_path,
                        format!("Background task failed: {command}\n\nReason:\n{reason}"),
                    );
                    settle_db(&db, &task_id, "failed", &reason);
                    prune_background_tasks(&registry, &db, &session_id);
                    tracing::warn!("后台任务 {task_id}（{command}）失败: {reason}");
                    return;
                }
            };

            let exit_code = output.status.code();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail = tail_chars(&format!("{stdout}\n{stderr}"), NOTICE_TAIL_CHARS);
            let exit_text = exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".into());
            if finish_or_hand_back(TaskFinalize {
                guard,
                foreground: foreground.as_ref(),
                registry: &registry,
                session_id: &session_id,
                task_id: &task_id,
                status: TaskStatus::Done { exit: exit_code },
                output: foreground_output(exit_code, &stdout, &stderr),
                notice: format!(
                    "Background task completed (exit {}): {}\n\nOutput tail:\n{}",
                    exit_text, command, tail,
                ),
                notify_after_waiter_drops: true,
            }) {
                return;
            }
            insert_db(&db, &task_id, &session_id, &owner, &summary, &started_at);
            write_output(&out_path, format!("{stdout}\n{stderr}"));
            settle_db(
                &db,
                &task_id,
                "done",
                &format!(
                    "exit {}",
                    exit_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "unknown".into())
                ),
            );
            prune_background_tasks(&registry, &db, &session_id);
        });

        task_id_ret
    }
}

struct TaskFinalize<'a> {
    guard: TaskGuard,
    foreground: Option<&'a Arc<ForegroundHandoff>>,
    registry: &'a TaskRegistry,
    session_id: &'a str,
    task_id: &'a str,
    status: TaskStatus,
    output: String,
    notice: String,
    notify_after_waiter_drops: bool,
}

/// 等待者还在时直接回传，避免同一次命令既作为工具结果返回、又作为通知注入；
/// 等待者已放弃时按后台任务收尾。取消类终态保持原语义：不主动通知。
fn finish_or_hand_back(task: TaskFinalize<'_>) -> bool {
    let TaskFinalize {
        guard,
        foreground,
        registry,
        session_id,
        task_id,
        status,
        output,
        notice,
        notify_after_waiter_drops,
    } = task;
    let handed_back = foreground
        .map(|handoff| handoff.complete(status.clone(), output))
        .unwrap_or(false);

    if handed_back {
        guard.settle(status);
        registry.remove_task(session_id, task_id);
        return true;
    }

    if notify_after_waiter_drops {
        guard.finish(status, notice);
    } else {
        guard.settle(status);
    }
    false
}

fn foreground_output(exit_code: Option<i32>, stdout: &str, stderr: &str) -> String {
    if exit_code.unwrap_or(1) == 0 {
        stdout.to_string()
    } else {
        format!(
            "exit code {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            exit_code.unwrap_or(-1),
            stdout,
            stderr,
        )
    }
}

/// 持久层落定（失败可忽略：内存登记表才是状态真源）
fn settle_db(db: &Option<crate::repo::Db>, id: &str, status: &str, outcome: &str) {
    if let Some(db) = db {
        crate::repo::background_repo::settle(db, id, status, outcome, &crate::util::now_iso());
    }
}

fn insert_db(
    db: &Option<crate::repo::Db>,
    id: &str,
    session_id: &str,
    agent_id: &str,
    command: &str,
    started_at: &str,
) {
    if let Some(db) = db {
        crate::repo::background_repo::insert_running(
            db, id, session_id, agent_id, command, started_at,
        );
    }
}

fn prune_background_tasks(registry: &TaskRegistry, db: &Option<crate::repo::Db>, session_id: &str) {
    let removed = registry.prune(session_id, MAX_TERMINAL_TASKS);
    let mut ids = Vec::new();
    for record in removed {
        if !record.kind.is_background_command() {
            continue;
        }
        let _ = std::fs::remove_file(output_path_for(session_id, &record.agent_id, &record.id));
        ids.push(record.id.clone());
    }
    if let Some(db) = db {
        crate::repo::background_repo::delete_many(db, &ids);
    }
}

fn write_output(path: &PathBuf, content: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!("后台任务输出目录创建失败: {e}");
        return;
    }
    if let Err(e) = std::fs::write(path, content) {
        tracing::warn!("后台任务输出落盘失败: {e}");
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
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        };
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
        assert_eq!(list[0].kind, TaskKind::background_command());
        assert!(matches!(list[0].status, TaskStatus::Running));

        let done = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("timed out waiting for completion")
            .expect("channel closed");
        assert_eq!(done.session_id, "session-1");
        assert_eq!(done.target_agent_id.as_deref(), Some("sub-worker"));
        assert!(
            done.text.contains("Background task completed"),
            "notice: {}",
            done.text
        );

        // 完成后落定
        let list = registry.list("session-1");
        assert!(
            matches!(list[0].status, TaskStatus::Done { .. }),
            "status = {:?}",
            list[0].status
        );
    }

    /// 前台等待者放弃后，同一任务完成时回到后台通知路径。
    #[tokio::test]
    async fn foreground_task_notifies_after_waiter_drops() {
        let registry = std::sync::Arc::new(TaskRegistry::new());
        let mgr = BackgroundTaskManager::new(registry.clone());
        let mut rx = registry.take_receiver().await.unwrap();
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        };

        let task = mgr.spawn_for_foreground(
            cmd.to_string(),
            None,
            "session-1".into(),
            "main".into(),
            &std::env::temp_dir(),
            tokio_util::sync::CancellationToken::new(),
        );
        drop(task.completion);

        let done = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("timed out waiting for completion")
            .expect("channel closed");
        assert_eq!(done.target_agent_id.as_deref(), Some("main"));
        assert!(
            done.text.contains("Background task completed"),
            "{}",
            done.text
        );
    }

    #[test]
    fn foreground_handoff_is_atomic() {
        let (tx, mut rx) = oneshot::channel();
        let handoff = ForegroundHandoff::new(tx);

        assert!(handoff.complete(TaskStatus::Done { exit: Some(0) }, "ok".to_string(),));
        assert!(handoff.promote());
        assert!(matches!(
            rx.try_recv().expect("completion should arrive"),
            ForegroundCompletion {
                status: TaskStatus::Done { exit: Some(0) },
                ..
            }
        ));

        let (tx, mut rx) = oneshot::channel();
        let handoff = ForegroundHandoff::new(tx);
        assert!(!handoff.promote());
        assert!(!handoff.complete(TaskStatus::Done { exit: Some(0) }, "ok".to_string(),));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn quick_foreground_command_does_not_create_persistent_task() {
        let registry = std::sync::Arc::new(TaskRegistry::new());
        let db = crate::repo::init_memory_db();
        let mut manager = std::sync::Arc::new(BackgroundTaskManager::new(registry.clone()));
        std::sync::Arc::get_mut(&mut manager)
            .expect("manager is uniquely owned")
            .set_db(db.clone());
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        };

        let task = manager.spawn_for_foreground(
            cmd.to_string(),
            Some("快速命令".to_string()),
            "session-1".to_string(),
            "main".to_string(),
            &std::env::temp_dir(),
            tokio_util::sync::CancellationToken::new(),
        );
        let output_path = output_path_for("session-1", "main", &task.task_id);
        let completion = tokio::time::timeout(std::time::Duration::from_secs(30), task.completion)
            .await
            .expect("command should finish")
            .expect("watcher should not stop");
        assert!(matches!(
            completion.status,
            TaskStatus::Done { exit: Some(0) }
        ));

        assert!(
            registry.list_for_agent("session-1", "main").is_empty(),
            "快速命令不应留下任务行"
        );
        assert!(
            crate::repo::background_repo::list_by_session(&db, "session-1").is_empty(),
            "快速命令不应写 background_tasks"
        );
        assert!(!output_path.exists(), "快速命令不应写输出文件");
    }

    #[tokio::test]
    async fn promoted_foreground_command_gets_persistent_task_row() {
        let registry = std::sync::Arc::new(TaskRegistry::new());
        let db = crate::repo::init_memory_db();
        let mut manager = std::sync::Arc::new(BackgroundTaskManager::new(registry.clone()));
        std::sync::Arc::get_mut(&mut manager)
            .expect("manager is uniquely owned")
            .set_db(db.clone());
        let cmd = if cfg!(target_os = "windows") {
            "Start-Sleep -Seconds 15"
        } else {
            "sleep 15"
        };
        let task = manager.spawn_for_foreground(
            cmd.to_string(),
            Some("慢命令".to_string()),
            "session-1".to_string(),
            "main".to_string(),
            &std::env::temp_dir(),
            tokio_util::sync::CancellationToken::new(),
        );
        assert!(!manager.promote_to_background(&task));

        let rows = crate::repo::background_repo::list_by_session(&db, "session-1");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].summary, "慢命令");
        assert_eq!(rows[0].status, "running");

        let record = registry.find("session-1", &task.task_id).unwrap();
        let stop = record.stop.clone().expect("background task should stop");
        stop.stop().await;
    }

    #[test]
    fn pruning_removes_memory_db_and_output_together() {
        let registry = TaskRegistry::new();
        let db = crate::repo::init_memory_db();
        for i in 0..22 {
            let id = format!("t{i:02}");
            let path = output_path_for("session-1", "main", &id);
            write_output(&path, "ok");
            registry.register(
                "session-1",
                crate::agent::tasks::TaskRecord {
                    id: id.clone(),
                    agent_id: "main".into(),
                    kind: TaskKind::background_command(),
                    name: String::new(),
                    summary: id.clone(),
                    progress: None,
                    state_ref: None,
                    status: TaskStatus::Done { exit: Some(0) },
                    output: None,
                    stop: None,
                    started_at: format!("10:{i:02}"),
                    updated_at: format!("10:{i:02}"),
                },
            );
            crate::repo::background_repo::insert_running(
                &db,
                &id,
                "session-1",
                "main",
                &id,
                "10:00",
            );
            crate::repo::background_repo::settle(&db, &id, "done", "exit 0", "10:01");
        }

        prune_background_tasks(&registry, &Some(db.clone()), "session-1");

        assert_eq!(registry.list("session-1").len(), MAX_TERMINAL_TASKS);
        assert_eq!(
            crate::repo::background_repo::list_by_session(&db, "session-1").len(),
            MAX_TERMINAL_TASKS
        );
        for i in 0..2 {
            assert!(!output_path_for("session-1", "main", &format!("t{i:02}")).exists());
        }
        assert!(output_path_for("session-1", "main", "t21").exists());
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
