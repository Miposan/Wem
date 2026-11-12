//! Background — 后台命令执行体（显式后台与前台等待超时共用）
//!
//! 出生走统一通道（TaskRegistry::spawn）：登记、任务令牌、终态防护、
//! 通知、淘汰都在登记表那边；这里只管执行——起进程、收输出（增量落盘，
//! 运行中即可被 task_output 读到）、在进程结束时向 guard 报终态。
//! 长命令不必阻塞 loop：spawn 后立即返回
//! task_id，完成时经通知管线注入所属会话。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::io::AsyncWriteExt as _;
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tokio_util::task::TaskTracker;

use crate::agent::tasks::{
    TaskFailureReason, TaskGuard, TaskKind, TaskRegistry, TaskSpawn, TaskStatus,
};
use crate::agent::tools::shell_ops::build_shell_command;

/// 终态登记行保留条数上限（防无限增长；最旧的先出，输出文件一并清理）
const MAX_TERMINAL_TASKS: usize = 20;
/// 完成通知里携带的输出尾部长度
const NOTICE_TAIL_CHARS: usize = 2000;
/// 终止/失败后排干管道的等待上限（孙进程继承管道写端不肯退时，别挂住收尾）
const PIPE_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// 单个任务在内存里保留的每个输出流上限。完整输出持续写文件，内存只保尾部。
const OUTPUT_MEMORY_LIMIT: usize = 2 * 1024 * 1024;

/// 后台任务管理器（daemon 全局单例；ToolRegistry 持有）。
/// 执行体 + 持久层（background_tasks 表）；状态与令牌在统一登记表
pub struct BackgroundTaskManager {
    registry: std::sync::Arc<TaskRegistry>,
    /// 持久登记（None = 测试态，内存自足）
    db: Option<crate::repo::Db>,
    /// 每个会话的后台执行任务，销毁时必须等它们全部收尾。
    trackers: Mutex<HashMap<String, TaskTracker>>,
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

    /// 是否已转后台（等待者放弃；从这时起输出开始落盘可读）。
    /// Completed = 结果已交回前台，不算
    fn is_background(&self) -> bool {
        matches!(
            &*self.state.lock().unwrap_or_else(|e| e.into_inner()),
            HandoffState::Background
        )
    }
}

impl BackgroundTaskManager {
    pub fn new(registry: std::sync::Arc<TaskRegistry>) -> Self {
        Self {
            registry,
            db: None,
            trackers: Mutex::new(HashMap::new()),
        }
    }

    /// 注入持久登记目标（daemon 构造期、Arc 化之前调用一次）
    pub fn set_db(&mut self, db: crate::repo::Db) {
        self.db = Some(db);
    }

    fn spawn_task<F>(&self, session_id: &str, task: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let mut trackers = self.trackers.lock().unwrap_or_else(|e| e.into_inner());
        trackers
            .entry(session_id.to_string())
            .or_default()
            .spawn(task)
    }

    pub fn has_active_tasks(&self, session_id: &str) -> bool {
        self.trackers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .is_some_and(|tracker| !tracker.is_empty())
    }

    /// 关闭一个会话的后台任务入口并等待所有任务完成。
    pub async fn shutdown_session(&self, session_id: &str) {
        let tracker = self
            .trackers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        if let Some(tracker) = tracker {
            tracker.close();
            tracker.wait().await;
        }
    }

    /// 冷装载后恢复后台命令的登记行。进程随旧 daemon 消失，读侧事实仍在：
    /// 状态来自 background_tasks，输出仍绑定原落盘文件。
    pub fn restore_history(
        &self,
        session_id: &str,
        rows: &[crate::repo::background_repo::BackgroundTaskRow],
    ) {
        let registry = self.registry.clone();
        for row in rows {
            if registry.find(session_id, &row.id).is_some() {
                continue;
            }
            let path = output_path_for(session_id, &row.origin_agent, &row.id);
            let updated_at = row
                .settled_at
                .clone()
                .unwrap_or_else(|| row.started_at.clone());
            registry.register(
                session_id,
                crate::agent::tasks::TaskRecord {
                    id: row.id.clone(),
                    agent_id: row.origin_agent.clone(),
                    kind: crate::agent::tasks::TaskKind::background_command(),
                    name: String::new(),
                    summary: row.summary.clone(),
                    progress: None,
                    state_ref: None,
                    status: restored_status(row),
                    output: Some(std::sync::Arc::new(
                        crate::agent::tasks::output_sources::FileOutput::new(path),
                    )),
                    stop: None,
                    started_at: row.started_at.clone(),
                    updated_at,
                },
            );
        }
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
        // kill_on_drop：取消分支显式 start_kill，kill_on_drop 兜底
        // （整个监视任务被丢弃时 child 随之 drop 被杀，不留孤儿进程）
        cmd.kill_on_drop(true);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let task_id = guard.id.clone();
        let registry = self.registry.clone();
        let task_id_ret = guard.id.clone();
        let tracker_session = session_id.clone();

        self.spawn_task(&tracker_session, async move {
            // 输出聚合状态由异步锁串行推进；文件句柄是 tokio::fs::File，
            // 磁盘写入不占 tokio worker。内存聚合仍有界，等待写盘自然对
            // 管道施加背压。前台任务转后台前不落盘：等待期内快速完成的
            // 命令不产生输出文件（既有不变量）。
            let output = Arc::new(AsyncMutex::new(OutputState::new(out_path.clone())));
            if foreground.is_none() {
                output.lock().await.ensure_streaming().await;
            }

            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(e) => {
                    // 起进程就失败：没有管道输出，失败说明直接进文件
                    let reason = format!("spawn failed: {e}");
                    let failure = TaskFailureReason::command(reason.clone());
                    let failure_for_status = failure.clone();
                    if finish_or_hand_back(TaskFinalize {
                        guard,
                        foreground: foreground.as_ref(),
                        registry: &registry,
                        session_id: &session_id,
                        task_id: &task_id,
                        status: TaskStatus::Failed(failure_for_status),
                        output: format!("Background command failed: {reason}"),
                        notice: format!("Background task failed: {command}\n\nReason:\n{reason}"),
                        notify_after_waiter_drops: true,
                    }) {
                        return;
                    }
                    insert_db(&db, &task_id, &session_id, &owner, &summary, &started_at);
                    let mut output = output.lock().await;
                    output
                        .push_notice(&format!(
                            "Background task failed: {command}\n\nReason:\n{reason}"
                        ))
                        .await;
                    output.close().await;
                    drop(output);
                    settle_failure_db(&db, &task_id, &failure);
                    prune_background_tasks(&registry, &db, &session_id).await;
                    tracing::warn!("后台任务 {task_id}（{command}）失败: {reason}");
                    return;
                }
            };

            // 读管道独立成任务：与 wait 并发推进（不进 select——它们没有
            //「完成」语义可触发分支，进程活着就该一直读）
            let stdout_task = tokio::spawn(drain_pipe(
                // launch 已把两条管道接成 piped，take 必命中
                child.stdout.take().expect("stdout piped in launch"),
                StreamTag::Stdout,
                output.clone(),
                foreground.clone(),
            ));
            let stderr_task = tokio::spawn(drain_pipe(
                child.stderr.take().expect("stderr piped in launch"),
                StreamTag::Stderr,
                output.clone(),
                foreground.clone(),
            ));

            tokio::select! {
                o = async { child.wait().await.map_err(|e| format!("wait failed: {e}")) } => match o {
                    Ok(status) => {
                        // 进程已退：管道随即 EOF（限时排干——孙进程占住
                        // 管道写端不肯退时，带着已收到的部分收尾，不挂死）
                        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stdout_task).await;
                        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stderr_task).await;
                        let exit_code = status.code();
                        // 全文只在等待者还可能收时才物化（回传按流分段）；
                        // 纯后台/已转后台只出尾部，不整段拷贝。
                        let waiter_alive = foreground
                            .as_ref()
                            .is_some_and(|h| !h.is_background());
                        let (stdout_text, stderr_text) = {
                            let output = output.lock().await;
                            if waiter_alive {
                                (output.stdout_text(), output.stderr_text())
                            } else {
                                (String::new(), String::new())
                            }
                        };

                        // 先原子尝试交回前台。等待期内尚未开输出文件，快速命令
                        // 直接返回时也不物化附属文件。交接失败（已转后台 /
                        // 接收端消失）才进入后台持久化与失败判定。
                        let direct_status = TaskStatus::Done { exit: exit_code };
                        if waiter_alive
                            && foreground.as_ref().is_some_and(|handoff| {
                                handoff.complete(
                                    direct_status.clone(),
                                    foreground_output(exit_code, &stdout_text, &stderr_text),
                                )
                            })
                        {
                            guard.settle(direct_status);
                            registry.remove_task(&session_id, &task_id);
                            return;
                        }

                        let (tail, write_error) = {
                            let mut output = output.lock().await;
                            // 后台任务必须留下可读文件；转后台前的历史字节由
                            // 有界内存快照补齐，随后封闭 writer。
                            output.ensure_streaming().await;
                            output.close().await;
                            (output.tail_text(NOTICE_TAIL_CHARS), output.write_error.clone())
                        };
                        let exit_text = exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "unknown".into());
                        let (task_status, notice) = if let Some(error) = write_error {
                            (
                                TaskStatus::Failed(
                                    TaskFailureReason::output_persistence(error.clone()),
                                ),
                                format!(
                                    "Background task completed (exit {}): {}\n\nOutput persistence failed:\n{}",
                                    exit_text, command, error,
                                ),
                            )
                        } else {
                            (
                                TaskStatus::Done { exit: exit_code },
                                format!(
                                    "Background task completed (exit {}): {}\n\nOutput tail:\n{}",
                                    exit_text, command, tail,
                                ),
                            )
                        };
                        let persisted_failure = match &task_status {
                            TaskStatus::Failed(reason) => Some(reason.clone()),
                            _ => None,
                        };
                        finish_or_hand_back(TaskFinalize {
                            guard,
                            foreground: None,
                            registry: &registry,
                            session_id: &session_id,
                            task_id: &task_id,
                            status: task_status,
                            output: String::new(),
                            notice,
                            notify_after_waiter_drops: true,
                        });
                        // 输出已在终态判定前 flush + close；这里只补持久登记。
                        insert_db(&db, &task_id, &session_id, &owner, &summary, &started_at);
                        if let Some(failure) = persisted_failure {
                            settle_failure_db(&db, &task_id, &failure);
                        } else {
                            settle_db(&db, &task_id, "done", &format!("exit {exit_text}"));
                        }
                        prune_background_tasks(&registry, &db, &session_id).await;
                    }
                    Err(reason) => {
                        // wait 失败：同样限时排干
                        let failure = TaskFailureReason::command(reason.clone());
                        let failure_for_status = failure.clone();
                        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stdout_task).await;
                        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stderr_task).await;
                        if finish_or_hand_back(TaskFinalize {
                            guard,
                            foreground: foreground.as_ref(),
                            registry: &registry,
                            session_id: &session_id,
                            task_id: &task_id,
                            status: TaskStatus::Failed(failure_for_status),
                            output: format!("Background command failed: {reason}"),
                            notice: format!("Background task failed: {command}\n\nReason:\n{reason}"),
                            notify_after_waiter_drops: true,
                        }) {
                            return;
                        }
                        insert_db(&db, &task_id, &session_id, &owner, &summary, &started_at);
                        // 失败说明连同此前部分输出留在文件（时间序一体）
                        let mut output = output.lock().await;
                        output
                            .push_notice(&format!("Background task failed: {command}\n\nReason:\n{reason}"))
                            .await;
                        output.close().await;
                        drop(output);
                        settle_failure_db(&db, &task_id, &failure);
                        prune_background_tasks(&registry, &db, &session_id).await;
                        tracing::warn!("后台任务 {task_id}（{command}）失败: {reason}");
                    }
                },
                _ = task_token.cancelled() => {
                    // 用户终止这一个：杀进程 → 限时排干管道 → 落 Cancelled，不通知
                    let _ = child.start_kill();
                    let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stdout_task).await;
                    let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stderr_task).await;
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
                    insert_db(&db, &task_id, &session_id, &owner, &summary, &started_at);
                    {
                        let mut output = output.lock().await;
                        output.push_notice("terminated by user").await;
                        output.close().await;
                    }
                    settle_db(&db, &task_id, "cancelled", "terminated by user");
                    prune_background_tasks(&registry, &db, &session_id).await;
                }
                _ = session_cancel.cancelled() => {
                    // 会话销毁：任务随会话终止（杀进程），不通知（无处可送）
                    let _ = child.start_kill();
                    let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stdout_task).await;
                    let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stderr_task).await;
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
                    insert_db(&db, &task_id, &session_id, &owner, &summary, &started_at);
                    {
                        let mut output = output.lock().await;
                        output.push_notice("cancelled: session destroyed").await;
                        output.close().await;
                    }
                    settle_db(&db, &task_id, "cancelled", "session destroyed");
                }
            }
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

/// 持久层用稳定标签保存失败类别；详细原因仍放在 outcome_summary。
fn failure_db_status(reason: &TaskFailureReason) -> &'static str {
    match reason {
        TaskFailureReason::CommandFailed { .. } => "failed-command",
        TaskFailureReason::SubAgentFailed { .. } => "failed-subagent",
        TaskFailureReason::OutputPersistenceFailed { .. } => "failed-output",
        TaskFailureReason::DaemonInterrupted { .. } => "interrupted",
    }
}

fn settle_failure_db(db: &Option<crate::repo::Db>, id: &str, reason: &TaskFailureReason) {
    settle_db(db, id, failure_db_status(reason), reason.reason());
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

async fn prune_background_tasks(
    registry: &TaskRegistry,
    db: &Option<crate::repo::Db>,
    session_id: &str,
) {
    let removed = registry.prune(session_id, MAX_TERMINAL_TASKS);
    let mut ids = Vec::new();
    for record in removed {
        if !record.kind.is_background_command() {
            continue;
        }
        let path = output_path_for(session_id, &record.agent_id, &record.id);
        let _ = tokio::fs::remove_file(path).await;
        ids.push(record.id.clone());
    }
    if let Some(db) = db {
        crate::repo::background_repo::delete_many(db, &ids);
    }
}

// ─── 输出聚合与增量落盘 ────────────────────────────────────────

/// 输出来自哪条管道
#[derive(Clone, Copy)]
enum StreamTag {
    Stdout,
    Stderr,
}

/// 后台命令的输出聚合态：两条管道的字节流汇成时间序全文（chrono，
/// 落盘内容——真实交织顺序），并各留分流副本（前台回传按 stdout/stderr
/// 分段用）。落盘是增量的：任务运行中 task_output 就能读到已产出部分。
/// 字节进字节出——不在块边界做 UTF-8 解码（切在多字节字符中间也不损坏，
/// 文本视图在快照/读取时统一 lossy 转换）
struct OutputState {
    path: PathBuf,
    sink: OutputSink,
    /// 已开始落盘（打开追加句柄、补写历史字节）；运行期保持打开。
    streaming: bool,
    file: Option<tokio::fs::File>,
    write_error: Option<String>,
    /// 终态已封闭：迟到管道块只被忽略，不再重建或改写文件。
    closed: bool,
}

/// 仅保存有界内存投影；文件 I/O 状态由外层 OutputState 管理。
struct OutputSink {
    chrono: BoundedBytes,
    stdout: BoundedBytes,
    stderr: BoundedBytes,
}

#[derive(Default)]
struct BoundedBytes {
    /// 从队首淘汰最旧字节，避免高输出时反复搬移整个 2 MiB 缓冲。
    data: VecDeque<u8>,
    dropped: usize,
}

impl BoundedBytes {
    fn push(&mut self, bytes: &[u8]) {
        self.data.extend(bytes.iter().copied());
        if self.data.len() <= OUTPUT_MEMORY_LIMIT {
            return;
        }
        let drop = self.data.len() - OUTPUT_MEMORY_LIMIT;
        self.data.drain(..drop);
        self.dropped = self.dropped.saturating_add(drop);
    }

    fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    fn to_vec(&self) -> Vec<u8> {
        self.data.iter().copied().collect()
    }

    fn text(&self) -> String {
        let mut text = String::new();
        if self.dropped > 0 {
            text.push_str(&format!(
                "[... {} earlier output bytes omitted ...]\n",
                self.dropped
            ));
        }
        text.push_str(&String::from_utf8_lossy(&self.to_vec()));
        text
    }
}

impl OutputSink {
    fn new() -> Self {
        Self {
            chrono: BoundedBytes::default(),
            stdout: BoundedBytes::default(),
            stderr: BoundedBytes::default(),
        }
    }

    /// 一块输出到达：只推进有界内存投影。
    fn push(&mut self, tag: StreamTag, bytes: &[u8]) {
        self.chrono.push(bytes);
        match tag {
            StreamTag::Stdout => {
                self.stdout.push(bytes);
            }
            StreamTag::Stderr => {
                self.stderr.push(bytes);
            }
        }
    }

    /// 终态说明（失败原因 / 终止标记）：只进时间序文件，不进分流副本
    ///（前台回传不该看到系统文字）；已有部分输出时换行隔开。
    fn notice_bytes(&self, text: &str) -> Vec<u8> {
        let mut notice = Vec::with_capacity(text.len() + 2);
        if !self.chrono.is_empty() {
            notice.push(b'\n');
        }
        notice.extend_from_slice(text.as_bytes());
        notice.push(b'\n');
        notice
    }

    fn push_notice_bytes(&mut self, notice: &[u8]) {
        self.chrono.push(notice);
    }

    fn chrono_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.chrono.data.len() + 64);
        if self.chrono.dropped > 0 {
            bytes.extend_from_slice(
                format!(
                    "[... {} earlier output bytes omitted ...]\n",
                    self.chrono.dropped
                )
                .as_bytes(),
            );
        }
        bytes.extend(self.chrono.data.iter().copied());
        bytes
    }

    /// 时间序全文的尾部 max_chars 个字符（完成通知用）。按最坏 4 字节/字符
    /// 从尾部粗切再对齐 UTF-8 边界——不整段物化
    fn tail_text(&self, max_chars: usize) -> String {
        let len = self.chrono.data.len();
        let mut start = len.saturating_sub(max_chars * 4);
        let mut tail = self
            .chrono
            .data
            .iter()
            .skip(start)
            .copied()
            .collect::<Vec<_>>();
        // 切点落在多字节字符中间时前移到字符边界（跳过续字节）
        while start < len && tail.first().is_some_and(|byte| byte & 0xC0 == 0x80) {
            tail.remove(0);
            start += 1;
        }
        let mut text = String::new();
        if self.chrono.dropped > 0 {
            text.push_str(&format!(
                "[... {} earlier output bytes omitted ...]\n",
                self.chrono.dropped
            ));
        }
        text.push_str(&tail_chars(&String::from_utf8_lossy(&tail), max_chars));
        text
    }

    /// stdout 全文（lossy；前台回传按流分段用）
    fn stdout_text(&self) -> String {
        self.stdout.text()
    }

    /// stderr 全文（lossy；前台回传按流分段用）
    fn stderr_text(&self) -> String {
        self.stderr.text()
    }
}

impl OutputState {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            sink: OutputSink::new(),
            streaming: false,
            file: None,
            write_error: None,
            closed: false,
        }
    }

    /// 两块输出可能从 stdout/stderr 并发到达；异步锁同时保护内存账目和
    /// 文件追加顺序，保证文件就是到达顺序。
    async fn push(&mut self, tag: StreamTag, bytes: &[u8], should_stream: bool) {
        if self.closed {
            return;
        }
        let was_streaming = self.streaming;
        self.sink.push(tag, bytes);
        if was_streaming {
            self.write(bytes).await;
        } else if should_stream {
            // 首次开始落盘时写入当前有界快照；本次 bytes 已在其中。
            self.ensure_streaming().await;
        }
    }

    async fn push_notice(&mut self, text: &str) {
        if self.closed {
            return;
        }
        let notice = self.sink.notice_bytes(text);
        self.sink.push_notice_bytes(&notice);
        if self.streaming {
            self.write(&notice).await;
        } else {
            self.ensure_streaming().await;
        }
    }

    /// 开始（或确认）落盘：建目录、开追加句柄、补写历史字节。幂等。
    /// 首次失败后锁存错误，避免每个输出块重复尝试同一故障。
    async fn ensure_streaming(&mut self) {
        if self.closed || self.streaming || self.write_error.is_some() {
            return;
        }
        if let Some(parent) = self.path.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            tracing::warn!("后台任务输出目录创建失败: {e}");
            self.write_error = Some(format!("创建输出目录失败: {e}"));
            return;
        }
        let mut file = match tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .await
        {
            Ok(file) => file,
            Err(e) => {
                tracing::warn!("后台任务输出文件打开失败: {e}");
                self.write_error = Some(format!("打开输出文件失败: {e}"));
                return;
            }
        };
        let pending = self.sink.chrono_bytes();
        if let Err(e) = file.write_all(&pending).await {
            tracing::warn!("后台任务输出落盘失败: {e}");
            self.write_error = Some(format!("写入输出文件失败: {e}"));
            return;
        }
        self.file = Some(file);
        self.streaming = true;
    }

    async fn write(&mut self, bytes: &[u8]) {
        if self.closed || self.write_error.is_some() {
            return;
        }
        let result = match self.file.as_mut() {
            Some(file) => file.write_all(bytes).await,
            None => return,
        };
        if let Err(e) = result {
            tracing::warn!("后台任务输出落盘失败: {e}");
            self.file = None;
            self.streaming = false;
            self.write_error = Some(format!("写入输出文件失败: {e}"));
        }
    }

    async fn flush(&mut self) {
        let result = match self.file.as_mut() {
            Some(file) => file.flush().await,
            None => return,
        };
        if let Err(e) = result {
            tracing::warn!("后台任务输出刷新失败: {e}");
            self.file = None;
            self.streaming = false;
            self.write_error = Some(format!("刷新输出文件失败: {e}"));
        }
    }

    /// 终态封闭 writer：刷新并释放句柄，迟到管道块只被忽略，不再改写文件。
    async fn close(&mut self) {
        self.flush().await;
        self.file = None;
        self.streaming = false;
        self.closed = true;
    }

    #[cfg(test)]
    async fn remove_file(&mut self) {
        self.close().await;
        let _ = tokio::fs::remove_file(&self.path).await;
    }

    fn tail_text(&self, max_chars: usize) -> String {
        self.sink.tail_text(max_chars)
    }

    fn stdout_text(&self) -> String {
        self.sink.stdout_text()
    }

    fn stderr_text(&self) -> String {
        self.sink.stderr_text()
    }
}

/// 读一条管道到 EOF，字节块推进聚合态。前台任务在转后台后的第一个
/// 字节块到达时补开落盘（等待期内的字节由 ensure 一次性补写）。
/// 写入使用 tokio::fs，等待磁盘完成期间不会占用 tokio worker。
async fn drain_pipe<R: tokio::io::AsyncRead + Unpin>(
    mut pipe: R,
    tag: StreamTag,
    output: Arc<AsyncMutex<OutputState>>,
    handoff: Option<Arc<ForegroundHandoff>>,
) {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 8192];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let should_stream = handoff
                    .as_ref()
                    .is_none_or(|handoff| handoff.is_background());
                output
                    .lock()
                    .await
                    .push(tag, &buf[..n], should_stream)
                    .await;
            }
        }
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

fn restored_status(
    row: &crate::repo::background_repo::BackgroundTaskRow,
) -> crate::agent::tasks::TaskStatus {
    match row.status.as_str() {
        "done" => {
            let exit = row
                .outcome_summary
                .as_deref()
                .and_then(|summary| summary.strip_prefix("exit "))
                .and_then(|text| text.parse::<i32>().ok());
            crate::agent::tasks::TaskStatus::Done { exit }
        }
        "failed-command" => crate::agent::tasks::TaskStatus::Failed(TaskFailureReason::command(
            row.outcome_summary
                .clone()
                .unwrap_or_else(|| "unknown command failure".into()),
        )),
        "failed-subagent" => crate::agent::tasks::TaskStatus::Failed(TaskFailureReason::sub_agent(
            row.outcome_summary
                .clone()
                .unwrap_or_else(|| "sub agent failed".into()),
        )),
        "failed-output" => {
            crate::agent::tasks::TaskStatus::Failed(TaskFailureReason::output_persistence(
                row.outcome_summary
                    .clone()
                    .unwrap_or_else(|| "output persistence failed".into()),
            ))
        }
        "interrupted" => {
            crate::agent::tasks::TaskStatus::Failed(TaskFailureReason::daemon_interrupted(
                row.outcome_summary
                    .clone()
                    .unwrap_or_else(|| "daemon restarted".into()),
            ))
        }
        _ => crate::agent::tasks::TaskStatus::Cancelled,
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
            crate::repo::background_repo::list_by_session(&db, "session-1")
                .unwrap()
                .is_empty(),
            "快速命令不应写 background_tasks"
        );
        assert!(
            !tokio::fs::try_exists(output_path).await.unwrap(),
            "快速命令不应写输出文件"
        );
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

        let rows = crate::repo::background_repo::list_by_session(&db, "session-1").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].summary, "慢命令");
        assert_eq!(rows[0].status, "running");

        let record = registry.find("session-1", &task.task_id).unwrap();
        let stop = record.stop.clone().expect("background task should stop");
        stop.stop().await;
    }

    #[tokio::test]
    async fn pruning_removes_memory_db_and_output_together() {
        let registry = TaskRegistry::new();
        let db = crate::repo::init_memory_db();
        for i in 0..22 {
            let id = format!("t{i:02}");
            let path = output_path_for("session-1", "main", &id);
            let mut output = OutputState::new(path);
            output.push_notice("ok").await;
            output.close().await;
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

        prune_background_tasks(&registry, &Some(db.clone()), "session-1").await;

        assert_eq!(registry.list("session-1").len(), MAX_TERMINAL_TASKS);
        assert_eq!(
            crate::repo::background_repo::list_by_session(&db, "session-1")
                .unwrap()
                .len(),
            MAX_TERMINAL_TASKS
        );
        for i in 0..2 {
            let path = output_path_for("session-1", "main", &format!("t{i:02}"));
            assert!(!tokio::fs::try_exists(path).await.unwrap());
        }
        assert!(
            tokio::fs::try_exists(output_path_for("session-1", "main", "t21"))
                .await
                .unwrap()
        );
    }

    #[test]
    fn tail_chars_takes_end_multibyte_safe() {
        assert_eq!(tail_chars("abc", 5), "abc");
        let s = "αβγδε".repeat(10);
        let tail = tail_chars(&s, 3);
        assert_eq!(tail.chars().count(), 3);
        assert!(s.ends_with(&tail));
    }

    /// 运行中的后台命令输出增量落盘：任务还挂着（sleep 未完）就能从
    /// 输出文件读到已产出部分——task_output 读的就是这个文件
    #[tokio::test]
    async fn running_background_output_is_readable_from_file() {
        let registry = std::sync::Arc::new(TaskRegistry::new());
        let mgr = BackgroundTaskManager::new(registry.clone());
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output early; Start-Sleep -Seconds 30"
        } else {
            "echo early; sleep 30"
        };
        let token = tokio_util::sync::CancellationToken::new();
        let task_id = mgr.spawn(
            cmd.to_string(),
            None,
            "session-stream".into(),
            "main".into(),
            &std::env::temp_dir(),
            token.clone(),
        );
        let path = output_path_for("session-stream", "main", &task_id);

        // 轮询等「early」落到文件（进程活着——sleep 30 远未到）
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut saw = false;
        while std::time::Instant::now() < deadline {
            if let Ok(text) = tokio::fs::read_to_string(&path).await
                && text.contains("early")
            {
                saw = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(saw, "任务运行中应能从落盘文件读到增量输出");

        // 收尾：停掉，别等 30 秒
        let record = registry
            .find("session-stream", &task_id)
            .expect("登记行还在");
        let stop = record.stop.clone().expect("后台任务应有停止入口");
        stop.stop().await;
        let _ = tokio::fs::remove_file(&path).await;
    }

    /// OutputState 账目：时间序与分流各自记账、终态说明不进分流、
    /// ensure 幂等（重复调用不重复写）
    #[tokio::test]
    async fn output_sink_keeps_streams_and_notice_separate() {
        let dir = std::env::temp_dir().join(format!("wem-sink-{}", uuid::Uuid::new_v4()));
        let path = dir.join("out.txt");
        let mut output = OutputState::new(path.clone());

        // 未落盘阶段也能先聚合（前台等待期）
        output.push(StreamTag::Stdout, b"out-1 ", false).await;
        output.push(StreamTag::Stderr, b"err-1 ", false).await;
        output.ensure_streaming().await; // 补写历史字节
        output.push(StreamTag::Stdout, b"out-2", true).await;
        output.push_notice("terminated by user").await;
        output.flush().await;

        let file = tokio::fs::read_to_string(&path)
            .await
            .expect("文件应已写出");
        assert_eq!(file, "out-1 err-1 out-2\nterminated by user\n");
        assert_eq!(output.sink.stdout.to_vec(), b"out-1 out-2");
        assert_eq!(output.sink.stderr.to_vec(), b"err-1 ");

        // 幂等：重复 ensure 不产生重复内容
        output.ensure_streaming().await;
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), file);
        output.remove_file().await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
