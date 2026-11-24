//! Background — 后台命令执行体（显式后台与前台等待超时共用）
//!
//! 出生走统一通道（TaskRegistry::spawn）：登记、任务令牌、终态防护、
//! 通知、淘汰都在登记表那边；这里只管执行——起进程、收输出（增量落盘，
//! 运行中即可被 task_output 读到）、在进程结束时向 guard 报终态。
//! 长命令不必阻塞 loop：spawn 后立即返回
//! task_id，完成时进入所属 Session 的通知管线。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::io::AsyncWriteExt as _;
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tokio_util::task::TaskTracker;

use crate::agent::shell::build_shell_command;
use crate::agent::tasks::{
    Notice, TaskFailureReason, TaskGuard, TaskKind, TaskRegistry, TaskSpawn, TaskStatus,
};

/// 终态登记行保留条数上限（防无限增长；最旧的先出，输出文件一并清理）
const MAX_TERMINAL_TASKS: usize = 20;
/// 完成通知里携带的输出尾部长度
const NOTICE_TAIL_CHARS: usize = 2000;
/// 进度报告里携带的输出尾部长度
const PROGRESS_TAIL_CHARS: usize = 1200;
/// 保底提醒间隔：任务连续这么久没有任何通知送达 agent，就唤醒它一次。
///
/// 防的不是任务失败（那有终态通知），而是「任务还活着、双方却失联」——
/// 一条挂住的后台命令可以几小时不吐一个字，没有这一档，agent 与用户
/// 都只能干等。它只提醒，不终止：要不要停由 agent 自己决定
const SILENCE_REMINDER: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// 终止/失败后排干管道的等待上限（孙进程继承管道写端不肯退时，别挂住收尾）
const PIPE_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// 单个任务在内存里保留的每个输出流上限。完整输出持续写文件，内存只保尾部。
const OUTPUT_MEMORY_LIMIT: usize = 2 * 1024 * 1024;

/// Session 私有的后台任务管理器。
/// 执行体 + 持久层（background_tasks 表）；状态与令牌在本会话登记表
pub struct BackgroundTaskManager {
    registry: std::sync::Arc<TaskRegistry>,
    session_id: String,
    /// 持久登记（None = 测试态，内存自足）
    db: Option<crate::repo::Db>,
    /// 本会话的后台执行任务 + 关闭标记。销毁时必须等它们全部收尾；
    /// 只关闭、不取走（取走会让后续 spawn 新建一个挡不住新任务的表）。
    /// 「是否已关闭」与收编在同一把锁里判读：spawn 与 shutdown 交错时，
    /// 不会出现「关闭之后又起一个没人等的任务」
    gate: Mutex<TrackerGate>,
}

struct TrackerGate {
    tracker: TaskTracker,
    closed: bool,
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
    agent_id: String,
    started_at: String,
    handoff: Arc<ForegroundHandoff>,
}

struct BackgroundLaunch {
    command: String,
    summary: Option<String>,
    agent_id: String,
    working_dir: std::path::PathBuf,
    session_cancel: tokio_util::sync::CancellationToken,
    foreground: Option<Arc<ForegroundHandoff>>,
    /// 周期进度上报间隔（None = 不报）
    report_every: Option<std::time::Duration>,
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
    pub fn new(session_id: String, registry: std::sync::Arc<TaskRegistry>) -> Self {
        Self {
            registry,
            session_id,
            db: None,
            gate: Mutex::new(TrackerGate {
                tracker: TaskTracker::new(),
                closed: false,
            }),
        }
    }

    /// 注入持久登记目标（daemon 构造期、Arc 化之前调用一次）
    pub fn set_db(&mut self, db: crate::repo::Db) {
        self.db = Some(db);
    }

    /// 收编一个后台执行任务。返回 false = 管理器已关闭（会话销毁中），
    /// 调用方必须自己把刚登记的登记行收尾，别留一条永远 running 的幽灵行
    fn spawn_task<F>(&self, task: F) -> bool
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if gate.closed {
            tracing::warn!("后台任务管理器已关闭（会话销毁中），拒绝新任务");
            return false;
        }
        gate.tracker.spawn(task);
        true
    }

    pub fn has_active_tasks(&self) -> bool {
        !self
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tracker
            .is_empty()
    }

    /// 关闭后台任务入口并等待所有任务完成。关闭标记与「拒绝新任务」在同一把锁里
    /// 判读，所以返回之后不会再有任务悄悄跑起来
    pub async fn shutdown(&self) {
        let tracker = {
            let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            gate.closed = true;
            gate.tracker.clone()
        };
        tracker.close();
        tracker.wait().await;
    }

    /// 冷装载后恢复后台命令的登记行。进程随旧 daemon 消失，读侧事实仍在：
    /// 状态来自 background_tasks，输出仍绑定原落盘文件。
    pub fn restore_history(&self, rows: &[crate::repo::background_repo::BackgroundTaskRow]) {
        let registry = self.registry.clone();
        for row in rows {
            if registry.find(&row.id).is_some() {
                continue;
            }
            let path = output_path_for(&self.session_id, &row.origin_agent, &row.id);
            let updated_at = row
                .settled_at
                .clone()
                .unwrap_or_else(|| row.started_at.clone());
            registry.register(crate::agent::tasks::TaskRecord {
                id: row.id.clone(),
                agent_id: row.origin_agent.clone(),
                kind: crate::agent::tasks::TaskKind::background_command(),
                summary: row.summary.clone(),
                status: restored_status(row),
                output: Some(std::sync::Arc::new(
                    crate::agent::tasks::output_sources::FileOutput::new(path),
                )),
                stop: None,
                started_at: row.started_at.clone(),
                updated_at,
            });
        }
    }

    /// 后台执行命令：起进程立即返回 task_id。
    /// 输出写 sessions/<sid>/agents/<agent_id>/tools/bg-<id>.txt；完成时经
    /// 通知管线送回发起 agent。终态的落定走 guard（CAS：用户先终止的话
    /// 自然完成的写被拒绝、不发通知）
    /// summary：界面上这条任务的摘要（模型给的一句话说明优先；None = 用命令串）。
    /// 执行单元条读它——「跑测试套件」比一长串 cargo 参数好认。
    /// report_every：按此周期把「已运行时长 + 输出尾部」作为进度通知送回
    /// 发起 agent（None = 不报）。只在有新增输出时发——没有动静的任务
    /// 不需要报「还是没动静」
    pub fn spawn_with_report(
        &self,
        command: String,
        summary: Option<String>,
        agent_id: String,
        working_dir: &std::path::Path,
        session_cancel: tokio_util::sync::CancellationToken,
        report_every: Option<std::time::Duration>,
    ) -> String {
        self.launch(BackgroundLaunch {
            command,
            summary,
            agent_id,
            working_dir: working_dir.to_path_buf(),
            session_cancel,
            foreground: None,
            report_every,
        })
    }

    /// 以前台方式启动后台执行体：调用方先等 completion；超时放弃等待后，
    /// 同一条任务继续运行，完成时走统一通知管线。
    pub fn spawn_for_foreground(
        &self,
        command: String,
        summary: Option<String>,
        agent_id: String,
        working_dir: &std::path::Path,
        session_cancel: tokio_util::sync::CancellationToken,
    ) -> ForegroundTask {
        let (completion_tx, completion_rx) = oneshot::channel();
        let handoff = Arc::new(ForegroundHandoff::new(completion_tx));
        let started_at = crate::util::now_iso();
        let persisted_command = command.clone();
        let persisted_summary = summary.clone();
        let persisted_agent = agent_id.clone();
        let task_id = self.launch(BackgroundLaunch {
            command,
            summary,
            agent_id,
            working_dir: working_dir.to_path_buf(),
            session_cancel,
            foreground: Some(handoff.clone()),
            // 前台等待期内命令的输出直接作为工具结果回传，再报一遍进度是重复信息
            report_every: None,
        });
        ForegroundTask {
            task_id,
            completion: completion_rx,
            command: persisted_command,
            summary: persisted_summary,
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
                &self.session_id,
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
            agent_id,
            working_dir,
            session_cancel,
            foreground,
            report_every,
        } = launch;
        let session_id = self.session_id.clone();
        // 出生后 id 才有，输出源给定位闭包（读法 = 读落盘文件）
        let sid = session_id.clone();
        let owner = agent_id.clone();
        let output_owner = owner.clone();
        let task_token = tokio_util::sync::CancellationToken::new();
        let stop_token = task_token.clone();
        let summary = summary.unwrap_or_else(|| command.clone());
        let guard = self.registry.clone().spawn(TaskSpawn {
            agent_id: agent_id.clone(),
            kind: TaskKind::background_command(),
            summary: summary.clone(),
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
        // 终态收尾的共享上下文：五个终态分支在 TaskFinalizer::settle 汇合，
        // 分支里只留差异（杀进程、终态、文案）
        let finalizer = TaskFinalizer {
            registry: registry.clone(),
            db: db.clone(),
            task_id: task_id.clone(),
            session_id: session_id.clone(),
            owner: owner.clone(),
            summary: summary.clone(),
            started_at: started_at.clone(),
        };
        let started = self.spawn_task(async move {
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
                    let notice = format!("Background task failed: {command}\n\nReason:\n{reason}");
                    if finalizer
                        .settle(
                            &output,
                            TaskFinalize {
                                guard,
                                foreground: foreground.as_ref(),
                                status: TaskStatus::Failed(failure.clone()),
                                output: format!("Background command failed: {reason}"),
                                notice: notice.clone(),
                                notify_after_waiter_drops: true,
                            },
                            Some(&notice),
                            Some(PersistedOutcome::from_failure(&failure)),
                            true,
                        )
                        .await
                    {
                        return;
                    }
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

            // 周期进度独立成任务：与读管道同理——它没有「完成」语义，进程
            // 活着就该按拍报，不参与 select 的终态竞争。句柄随本任务结束
            // drop（RAII 停拍），否则任务收尾后它还会继续往上下文里发进度
            let _ticker = BackgroundTicker::start(
                report_every,
                output.clone(),
                registry.clone(),
                owner.clone(),
                task_id.clone(),
            );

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
                            registry.remove_task(&task_id);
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
                        let persisted = PersistedOutcome::from_status(&task_status);
                        finalizer
                            .settle(
                                &output,
                                TaskFinalize {
                                    guard,
                                    // 前台交接已在上面原子尝试过，回落恒按后台收尾
                                    foreground: None,
                                    status: task_status,
                                    output: String::new(),
                                    notice,
                                    notify_after_waiter_drops: true,
                                },
                                // 输出已在终态判定前 flush + close
                                None,
                                persisted,
                                true,
                            )
                            .await;
                    }
                    Err(reason) => {
                        // wait 失败：同样限时排干
                        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stdout_task).await;
                        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stderr_task).await;
                        let failure = TaskFailureReason::command(reason.clone());
                        let notice = format!("Background task failed: {command}\n\nReason:\n{reason}");
                        if finalizer
                            .settle(
                                &output,
                                TaskFinalize {
                                    guard,
                                    foreground: foreground.as_ref(),
                                    status: TaskStatus::Failed(failure.clone()),
                                    output: format!("Background command failed: {reason}"),
                                    notice: notice.clone(),
                                    notify_after_waiter_drops: true,
                                },
                                // 失败说明连同此前部分输出留在文件（时间序一体）
                                Some(&notice),
                                Some(PersistedOutcome::from_failure(&failure)),
                                true,
                            )
                            .await
                        {
                            return;
                        }
                        tracing::warn!("后台任务 {task_id}（{command}）失败: {reason}");
                    }
                },
                _ = task_token.cancelled() => {
                    // 用户终止这一个：杀进程 → 限时排干管道 → 落 Cancelled，不通知
                    let _ = child.start_kill();
                    let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stdout_task).await;
                    let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stderr_task).await;
                    // 这是 select 分支的末尾，落定之后本就无事可做：settle 的
                    // 布尔返回值没有第二个用处，不写成 if ... { return; }
                    finalizer
                        .settle(
                            &output,
                            TaskFinalize {
                                guard,
                                foreground: foreground.as_ref(),
                                status: TaskStatus::Cancelled,
                                output: "Command cancelled".to_string(),
                                notice: String::new(),
                                notify_after_waiter_drops: false,
                            },
                            Some("terminated by user"),
                            Some(PersistedOutcome::Cancelled("terminated by user".into())),
                            true,
                        )
                        .await;
                }
                _ = session_cancel.cancelled() => {
                    // 会话销毁：任务随会话终止（杀进程），不通知（无处可送）；
                    // 也不做终态淘汰——登记行随会话一起走
                    let _ = child.start_kill();
                    let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stdout_task).await;
                    let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stderr_task).await;
                    // 同上：分支末尾，落定即收工
                    finalizer
                        .settle(
                            &output,
                            TaskFinalize {
                                guard,
                                foreground: foreground.as_ref(),
                                status: TaskStatus::Cancelled,
                                output: "Command cancelled".to_string(),
                                notice: String::new(),
                                notify_after_waiter_drops: false,
                            },
                            Some("cancelled: session destroyed"),
                            Some(PersistedOutcome::Cancelled("session destroyed".into())),
                            false,
                        )
                        .await;
                }
            }
        });

        if !started {
            // 管理器已关闭（会话销毁中）：执行体没跑起来，刚登记的 Running 行必须自己收尾，
            // 否则 task_list 里留一条永远 running 的幽灵行，持久行也停在 running
            self.registry.remove_task(&task_id_ret);
            settle_db(
                &self.db,
                &task_id_ret,
                &PersistedOutcome::Cancelled("session closing".into()),
            );
        }
        task_id_ret
    }
}

struct TaskFinalize<'a> {
    guard: TaskGuard,
    foreground: Option<&'a Arc<ForegroundHandoff>>,
    status: TaskStatus,
    /// 交回前台时作为工具结果的文本
    output: String,
    /// 完成通知文案（取消类终态为空 = 不通知）
    notice: String,
    notify_after_waiter_drops: bool,
}

/// 终态公共收尾的共享上下文：登记表句柄、持久目标与任务身份。监视任务
/// 的五个终态分支（spawn 失败 / wait 失败 / 正常完成 / 用户终止 / 会话销毁）
/// 在 settle 汇合，分支里只留差异
struct TaskFinalizer {
    registry: Arc<TaskRegistry>,
    /// 持久登记（None = 测试态，内存自足）
    db: Option<crate::repo::Db>,
    task_id: String,
    session_id: String,
    owner: String,
    summary: String,
    started_at: String,
}

impl TaskFinalizer {
    /// 终态公共收尾：试交前台（成 = 任务已了，返回 true，调用方直接
    /// return）→ 否则内存落定 + 通知 → 补持久登记行 → 输出追加尾注并封闭
    ///（epilogue = None：终态判定前已 flush + close）→ 持久行落定 → 淘汰
    /// 超限终态行（prune = false：会话销毁路径不清理，行随库走）
    async fn settle(
        &self,
        output: &Arc<AsyncMutex<OutputState>>,
        finalize: TaskFinalize<'_>,
        epilogue: Option<&str>,
        persisted: Option<PersistedOutcome>,
        prune: bool,
    ) -> bool {
        if self.finish_or_hand_back(finalize) {
            return true;
        }
        insert_db(
            &self.db,
            &self.task_id,
            &self.session_id,
            &self.owner,
            &self.summary,
            &self.started_at,
        );
        if let Some(epilogue) = epilogue {
            let mut output = output.lock().await;
            output.push_notice(epilogue).await;
            output.close().await;
        }
        if let Some(outcome) = persisted.as_ref() {
            settle_db(&self.db, &self.task_id, outcome);
        }
        if prune {
            prune_background_tasks(&self.registry, &self.db, &self.session_id).await;
        }
        false
    }

    /// 等待者还在时直接回传，避免同一次命令既作为工具结果返回、又作为通知
    /// 注入；等待者已放弃时按后台任务收尾。取消类终态保持原语义：不主动通知
    fn finish_or_hand_back(&self, finalize: TaskFinalize<'_>) -> bool {
        let TaskFinalize {
            guard,
            foreground,
            status,
            output,
            notice,
            notify_after_waiter_drops,
        } = finalize;
        let handed_back = foreground
            .map(|handoff| handoff.complete(status.clone(), output))
            .unwrap_or(false);

        if handed_back {
            guard.settle(status);
            self.registry.remove_task(&self.task_id);
            return true;
        }

        if notify_after_waiter_drops {
            guard.finish(status, notice);
        } else {
            guard.settle(status);
        }
        false
    }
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

// ─── 持久登记的终态（写读同一张表）────────────────────────────

// background_tasks 的 status 列取值：写（label）与读（from_row）共用这一份，
// 改字面量只改这里
const PERSISTED_DONE: &str = "done";
const PERSISTED_FAILED_COMMAND: &str = "failed-command";
const PERSISTED_FAILED_SUB_AGENT: &str = "failed-subagent";
const PERSISTED_FAILED_OUTPUT: &str = "failed-output";
const PERSISTED_INTERRUPTED: &str = "interrupted";
const PERSISTED_CANCELLED: &str = "cancelled";

/// background_tasks 的终态。status 标签与 outcome_summary 的格式只在这里定义：
/// 写侧由内存终态投影（from_status），读侧由行反解（from_row）——两处各自硬编码
/// 字符串时，加一类失败就会有一边忘改，读回来的状态静默降级成 cancelled。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PersistedOutcome {
    Done { exit: Option<i32> },
    FailedCommand(String),
    FailedSubAgent(String),
    FailedOutput(String),
    Interrupted(String),
    Cancelled(String),
}

impl PersistedOutcome {
    /// 写侧：内存终态 → 持久形态（Running 不是终态，不落持久层）
    fn from_status(status: &TaskStatus) -> Option<Self> {
        match status {
            TaskStatus::Running => None,
            TaskStatus::Done { exit } => Some(Self::Done { exit: *exit }),
            TaskStatus::Failed(reason) => Some(Self::from_failure(reason)),
            TaskStatus::Cancelled => Some(Self::Cancelled("cancelled".into())),
        }
    }

    fn from_failure(reason: &TaskFailureReason) -> Self {
        match reason {
            TaskFailureReason::CommandFailed { reason } => Self::FailedCommand(reason.clone()),
            TaskFailureReason::SubAgentFailed { reason } => Self::FailedSubAgent(reason.clone()),
            TaskFailureReason::OutputPersistenceFailed { reason } => {
                Self::FailedOutput(reason.clone())
            }
            TaskFailureReason::DaemonInterrupted { reason } => Self::Interrupted(reason.clone()),
        }
    }

    /// 读侧：行 → 持久形态。未知标签按 cancelled 处理但留一条 warn——
    /// 将来新增标签漏改这里时，日志里看得见，不会静默当成功
    fn from_row(status: &str, outcome: Option<&str>) -> Self {
        let raw = outcome.unwrap_or_default();
        match status {
            PERSISTED_DONE => Self::Done {
                exit: raw
                    .strip_prefix("exit ")
                    .and_then(|text| text.parse::<i32>().ok()),
            },
            PERSISTED_FAILED_COMMAND => {
                Self::FailedCommand(text_or(raw, "unknown command failure"))
            }
            PERSISTED_FAILED_SUB_AGENT => Self::FailedSubAgent(text_or(raw, "sub agent failed")),
            PERSISTED_FAILED_OUTPUT => {
                Self::FailedOutput(text_or(raw, "output persistence failed"))
            }
            PERSISTED_INTERRUPTED => Self::Interrupted(text_or(raw, "daemon restarted")),
            _ => {
                if status != PERSISTED_CANCELLED {
                    tracing::warn!(status, "未知的后台任务终态标签，按 cancelled 处理");
                }
                Self::Cancelled(text_or(raw, "cancelled"))
            }
        }
    }

    /// 写侧：status 列
    fn label(&self) -> &'static str {
        match self {
            Self::Done { .. } => PERSISTED_DONE,
            Self::FailedCommand(_) => PERSISTED_FAILED_COMMAND,
            Self::FailedSubAgent(_) => PERSISTED_FAILED_SUB_AGENT,
            Self::FailedOutput(_) => PERSISTED_FAILED_OUTPUT,
            Self::Interrupted(_) => PERSISTED_INTERRUPTED,
            Self::Cancelled(_) => PERSISTED_CANCELLED,
        }
    }

    /// 写侧：outcome_summary 列。只有 done 有格式约定（"exit N"，读侧据此还原退出码）
    fn summary(&self) -> String {
        match self {
            Self::Done { exit } => format!(
                "exit {}",
                exit.map(|code| code.to_string())
                    .unwrap_or_else(|| "unknown".into())
            ),
            Self::FailedCommand(reason)
            | Self::FailedSubAgent(reason)
            | Self::FailedOutput(reason)
            | Self::Interrupted(reason)
            | Self::Cancelled(reason) => reason.clone(),
        }
    }

    /// 读侧：持久形态 → 内存终态
    fn to_status(&self) -> TaskStatus {
        match self {
            Self::Done { exit } => TaskStatus::Done { exit: *exit },
            Self::FailedCommand(reason) => {
                TaskStatus::Failed(TaskFailureReason::command(reason.clone()))
            }
            Self::FailedSubAgent(reason) => {
                TaskStatus::Failed(TaskFailureReason::sub_agent(reason.clone()))
            }
            Self::FailedOutput(reason) => {
                TaskStatus::Failed(TaskFailureReason::output_persistence(reason.clone()))
            }
            Self::Interrupted(reason) => {
                TaskStatus::Failed(TaskFailureReason::daemon_interrupted(reason.clone()))
            }
            Self::Cancelled(_) => TaskStatus::Cancelled,
        }
    }
}

/// 空的 outcome 用兜底文案（老库里可能有空列）
fn text_or(raw: &str, fallback: &str) -> String {
    if raw.is_empty() {
        fallback.to_string()
    } else {
        raw.to_string()
    }
}

/// 持久层落定（失败可忽略：内存登记表才是状态真源）
fn settle_db(db: &Option<crate::repo::Db>, id: &str, outcome: &PersistedOutcome) {
    if let Some(db) = db {
        crate::repo::background_repo::settle(
            db,
            id,
            outcome.label(),
            &outcome.summary(),
            &crate::util::now_iso(),
        );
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

async fn prune_background_tasks(
    registry: &TaskRegistry,
    db: &Option<crate::repo::Db>,
    session_id: &str,
) {
    let removed = registry.prune(MAX_TERMINAL_TASKS);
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

// ─── 周期进度节拍 ──────────────────────────────────────────────

/// 后台任务的两档通知节拍，共用同一个循环。
///
/// 两档是同一件事的两面——在任务跑完之前让 agent 知道它在干什么：间隔推送
/// （调用方指定才开）说明「还在动，进展到哪」，保底提醒（恒定开启）说明
/// 「它还活着，但很久没有动静了」。任一档送达都重置两档计时：刚说过话就
/// 不该立刻再被催一次。没有终态语义，所以不进监视用的 select，而是自己
/// 一个任务；句柄 drop 即停拍（RAII），否则任务收尾后还会继续往上下文里发
struct BackgroundTicker(tokio::task::JoinHandle<()>);

impl Drop for BackgroundTicker {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl BackgroundTicker {
    /// 起节拍。report_every 为 None（未开启间隔推送）时仍然起——保底提醒
    /// 是恒定那一档，与调用方是否设置间隔无关
    fn start(
        report_every: Option<std::time::Duration>,
        output: Arc<AsyncMutex<OutputState>>,
        registry: Arc<TaskRegistry>,
        owner: String,
        task_id: String,
    ) -> Self {
        Self::start_with(
            SILENCE_REMINDER,
            report_every,
            output,
            registry,
            owner,
            task_id,
        )
    }

    /// 节拍本体。静默阈值作为参数，测试才能用毫秒级窗口验证同一套逻辑
    fn start_with(
        silence: std::time::Duration,
        report_every: Option<std::time::Duration>,
        output: Arc<AsyncMutex<OutputState>>,
        registry: Arc<TaskRegistry>,
        owner: String,
        task_id: String,
    ) -> Self {
        Self(tokio::spawn(async move {
            let clock = std::time::Instant::now();
            // 已报告过的累计输出量：与新读数相等即「这一拍没动静」
            let mut reported_len = 0usize;
            // 两个绝对截止时刻。用截止时刻而不是「循环里重新 sleep」，是因为
            // 空拍（到点了但没有新输出）不该重置静默计时——否则设了间隔推送
            // 的任务一旦挂住，保底提醒永远等不到
            let mut next_report = report_every.map(|every| clock + every);
            let mut next_reminder = clock + silence;
            loop {
                let wake_at = match next_report {
                    Some(report) => report.min(next_reminder),
                    None => next_reminder,
                };
                tokio::time::sleep_until(tokio::time::Instant::from_std(wake_at)).await;
                let now = std::time::Instant::now();
                if next_report.is_some_and(|report| now >= report) {
                    // 有新增输出才报：没动静的任务反复报「还是没动静」只是噪音
                    let tail = output.lock().await.progress_if_new(&mut reported_len);
                    if let Some(tail) = tail {
                        registry.notify(Notice::task_progress(
                            &owner,
                            &task_id,
                            format!("已运行 {}：{tail}", human_elapsed(clock.elapsed())),
                        ));
                        // 送达才重置静默计时（空拍不算说过话）
                        next_reminder = now + silence;
                    }
                    next_report = report_every.map(|every| now + every);
                }
                if now >= next_reminder {
                    let tail = output.lock().await.tail_text(PROGRESS_TAIL_CHARS);
                    registry.notify(Notice::task_progress(
                        &owner,
                        &task_id,
                        format!(
                            "已运行 {}，仍无通知送达。最后几行输出：{tail}\n\
                             （任务还在跑，看一眼要不要停）",
                            human_elapsed(clock.elapsed())
                        ),
                    ));
                    next_reminder = now + silence;
                }
            }
        }))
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

    /// 进度视图：自上次报告后有新增输出时，返回最后 max_chars 个字符的尾部
    /// 并把进度推进一步；没有新增则返回 None（空报告只是噪音）。
    /// 长度取有界内存投影的累计接收量（含已淘汰的头部），所以长任务的
    /// 「有没有在长」在两兆上限之后依然判得出
    fn progress_if_new(&self, seen: &mut usize) -> Option<String> {
        let total = self.sink.chrono.dropped + self.sink.chrono.data.len();
        if total <= *seen {
            return None;
        }
        *seen = total;
        Some(self.sink.tail_text(PROGRESS_TAIL_CHARS))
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
    wem_protocol::paths::session_dir(session_id)
        .join("agents")
        .join(agent_id)
        .join("tools")
        .join(format!("bg-{id}.txt"))
}

/// 冷装载恢复：持久行 → 内存终态（读写同一张表，见 PersistedOutcome）
fn restored_status(
    row: &crate::repo::background_repo::BackgroundTaskRow,
) -> crate::agent::tasks::TaskStatus {
    PersistedOutcome::from_row(&row.status, row.outcome_summary.as_deref()).to_status()
}

/// 取字符串尾部（UTF-8 边界安全）
fn tail_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    s.chars().skip(count - max).collect()
}

/// 已运行时长的可读写法（进度报告里的一句话）：不足一分钟报秒，超过带分钟
fn human_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// 出生通道视角：spawn 登记、完成落定（状态只在登记表一份）
    #[tokio::test]
    async fn spawn_registers_in_task_registry() {
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let mgr = BackgroundTaskManager::new("session-1".into(), registry.clone());
        let mut rx = registry.take_receiver().await.unwrap();
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        };
        mgr.spawn_with_report(
            cmd.to_string(),
            None,
            "sub-worker".into(),
            &std::env::temp_dir(),
            tokio_util::sync::CancellationToken::new(),
            None,
        );

        // 出生即登记
        let list = registry.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].agent_id, "sub-worker");
        assert_eq!(list[0].kind, TaskKind::background_command());
        assert!(matches!(list[0].status, TaskStatus::Running));

        let done = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("timed out waiting for completion")
            .expect("channel closed");
        // 完成通知回到发起者：这个任务由 sub-worker 起的，就该通知它
        //（固定投主 agent 会让结束等待的子 agent 永远不被唤醒）
        assert_eq!(done.target_agent_id.as_deref(), Some("sub-worker"));
        assert!(
            done.text.contains("Background task completed"),
            "notice: {}",
            done.text
        );

        // 完成后落定
        let list = registry.list();
        assert!(
            matches!(list[0].status, TaskStatus::Done { .. }),
            "status = {:?}",
            list[0].status
        );
    }

    /// 前台等待者放弃后，同一任务完成时回到后台通知路径。
    #[tokio::test]
    async fn foreground_task_notifies_after_waiter_drops() {
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let mgr = BackgroundTaskManager::new("session-1".into(), registry.clone());
        let mut rx = registry.take_receiver().await.unwrap();
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        };

        let task = mgr.spawn_for_foreground(
            cmd.to_string(),
            None,
            "main".into(),
            &std::env::temp_dir(),
            tokio_util::sync::CancellationToken::new(),
        );
        drop(task.completion);

        let done = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("timed out waiting for completion")
            .expect("channel closed");
        assert_eq!(done.target_agent_id, None);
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
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let db = crate::repo::init_memory_db();
        let mut manager = std::sync::Arc::new(BackgroundTaskManager::new(
            "session-1".into(),
            registry.clone(),
        ));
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
            registry.list_for_agent("main").is_empty(),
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
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let db = crate::repo::init_memory_db();
        let mut manager = std::sync::Arc::new(BackgroundTaskManager::new(
            "session-1".into(),
            registry.clone(),
        ));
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
            "main".to_string(),
            &std::env::temp_dir(),
            tokio_util::sync::CancellationToken::new(),
        );
        assert!(!manager.promote_to_background(&task));

        let rows = crate::repo::background_repo::list_by_session(&db, "session-1").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].summary, "慢命令");
        assert_eq!(rows[0].status, "running");

        let record = registry.find(&task.task_id).unwrap();
        let stop = record.stop.clone().expect("background task should stop");
        stop.stop().await;
    }

    #[tokio::test]
    async fn pruning_removes_memory_db_and_output_together() {
        let registry = TaskRegistry::new_for_test();
        let db = crate::repo::init_memory_db();
        for i in 0..22 {
            let id = format!("t{i:02}");
            let path = output_path_for("session-1", "main", &id);
            let mut output = OutputState::new(path);
            output.push_notice("ok").await;
            output.close().await;
            registry.register(crate::agent::tasks::TaskRecord {
                id: id.clone(),
                agent_id: "main".into(),
                kind: TaskKind::background_command(),
                summary: id.clone(),
                status: TaskStatus::Done { exit: Some(0) },
                output: None,
                stop: None,
                started_at: format!("10:{i:02}"),
                updated_at: format!("10:{i:02}"),
            });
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

        assert_eq!(registry.list().len(), MAX_TERMINAL_TASKS);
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

    /// 保底提醒：静默满阈值提醒一次，继续静默在下一个阈值再提醒。
    /// 提醒自己也会重置计时，所以不会连发
    #[tokio::test]
    async fn silence_reminder_fires_on_threshold_and_repeats() {
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let mut notices = registry
            .take_receiver()
            .await
            .expect("测试注册表应有接收端");
        let dir = std::env::temp_dir().join(format!("wem-silence-{}", uuid::Uuid::new_v4()));
        let output = Arc::new(AsyncMutex::new(OutputState::new(dir.join("out.txt"))));
        let silence = std::time::Duration::from_millis(60);
        let _ticker = BackgroundTicker::start_with(
            silence,
            None,
            output,
            registry.clone(),
            "main".to_string(),
            "task-1".to_string(),
        );

        let started = std::time::Instant::now();
        let first = tokio::time::timeout(std::time::Duration::from_secs(3), notices.recv())
            .await
            .expect("保底提醒应到达")
            .expect("通道不应关闭");
        assert!(first.text.contains("仍无通知送达"), "{}", first.text);
        assert!(
            started.elapsed() >= silence,
            "不该在静默阈值之前提醒：{:?}",
            started.elapsed()
        );

        let second = tokio::time::timeout(std::time::Duration::from_secs(3), notices.recv())
            .await
            .expect("继续静默应在下一个阈值再提醒")
            .expect("通道不应关闭");
        assert!(second.text.contains("仍无通知送达"), "{}", second.text);
    }

    /// 进度视图的规矩：没新增输出就什么都不报（免得每拍刷一条「无输出」），
    /// 有新增才给尾部
    #[tokio::test]
    async fn progress_reports_only_when_output_grows() {
        let dir = std::env::temp_dir().join(format!("wem-progress-{}", uuid::Uuid::new_v4()));
        let mut output = OutputState::new(dir.join("out.txt"));
        let mut seen = 0usize;

        assert_eq!(output.progress_if_new(&mut seen), None, "还没有输出就不报");
        output.push(StreamTag::Stdout, b"step 1 ok\n", false).await;
        assert_eq!(
            output.progress_if_new(&mut seen).as_deref(),
            Some("step 1 ok\n")
        );
        assert_eq!(
            output.progress_if_new(&mut seen),
            None,
            "同一份输出不重复报"
        );

        let long = "x".repeat(PROGRESS_TAIL_CHARS + 50);
        output.push(StreamTag::Stdout, long.as_bytes(), false).await;
        let tail = output.progress_if_new(&mut seen).expect("有新输出就该报");
        assert_eq!(tail.chars().count(), PROGRESS_TAIL_CHARS);
        assert!(tail.chars().all(|ch| ch == 'x'), "{tail}");

        output.remove_file().await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    /// 运行中的后台命令输出增量落盘：任务还挂着（sleep 未完）就能从
    /// 输出文件读到已产出部分——task_output 读的就是这个文件
    #[tokio::test]
    async fn running_background_output_is_readable_from_file() {
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let mgr = BackgroundTaskManager::new("session-stream".into(), registry.clone());
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output early; Start-Sleep -Seconds 30"
        } else {
            "echo early; sleep 30"
        };
        let token = tokio_util::sync::CancellationToken::new();
        let task_id = mgr.spawn_with_report(
            cmd.to_string(),
            None,
            "main".into(),
            &std::env::temp_dir(),
            token.clone(),
            None,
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
        let record = registry.find(&task_id).expect("登记行还在");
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

    /// 持久状态标签写读同源：每一类终态写进库里再读回来，必须还是同一类。
    /// 这条测试盯的是「写侧一份 match、读侧一份 match」的漂移——
    /// 加一类失败却忘了改读侧时，恢复出来的会是 cancelled
    #[test]
    fn persisted_outcome_roundtrips_through_db() {
        let db = crate::repo::init_memory_db();
        let cases = [
            TaskStatus::Done { exit: Some(0) },
            TaskStatus::Done { exit: Some(130) },
            TaskStatus::Done { exit: None },
            TaskStatus::Failed(TaskFailureReason::command("spawn failed: no such file")),
            TaskStatus::Failed(TaskFailureReason::sub_agent("agent crashed")),
            TaskStatus::Failed(TaskFailureReason::output_persistence("disk full")),
            TaskStatus::Failed(TaskFailureReason::daemon_interrupted("daemon 重启")),
            TaskStatus::Cancelled,
        ];
        for (index, status) in cases.iter().enumerate() {
            let id = format!("t{index}");
            crate::repo::background_repo::insert_running(
                &db,
                &id,
                "session-1",
                "main",
                "cmd",
                "2026-01-01T00:00:00",
            );
            let written = PersistedOutcome::from_status(status).expect("终态应有持久形态");
            settle_db(&Some(db.clone()), &id, &written);

            let row = crate::repo::background_repo::list_by_session(&db, "session-1")
                .expect("查询")
                .into_iter()
                .find(|row| row.id == id)
                .expect("行还在");
            let read_back = PersistedOutcome::from_row(&row.status, row.outcome_summary.as_deref());
            assert_eq!(read_back, written, "持久形态往返后应一致: {id}");
            assert_eq!(
                read_back.to_status().label(),
                status.label(),
                "内存终态往返后应一致: {id}"
            );
        }
    }

    /// 关闭之后再 spawn 必须被拒：shutdown 取走 tracker 之后，
    /// 旧实现会新建一个没人等的 tracker，任务跑在 shutdown 视野之外
    #[tokio::test]
    async fn shutdown_waits_for_tasks_then_refuses_new_ones() {
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let mgr = BackgroundTaskManager::new("session-1".into(), registry);
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = finished.clone();
        assert!(
            mgr.spawn_task(async move {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }),
            "关闭前可以 spawn"
        );

        mgr.shutdown().await;
        assert!(
            finished.load(std::sync::atomic::Ordering::SeqCst),
            "shutdown 应等任务真正收尾"
        );
        assert!(!mgr.has_active_tasks());
        assert!(!mgr.spawn_task(async {}), "关闭后不再接受新任务");
        assert!(!mgr.has_active_tasks(), "被拒的任务不该进 tracker");
    }
}
