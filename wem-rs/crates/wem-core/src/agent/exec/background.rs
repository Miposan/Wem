//! Background — 后台命令执行体（显式后台与前台等待超时共用）
//!
//! 出生走统一通道（TaskRegistry::spawn）：登记、任务令牌、终态防护、
//! 通知、淘汰都在登记表那边；这里只管执行——起进程、收输出（增量落盘，
//! 运行中即可被 task_output 读到）、在进程结束时向 guard 报终态。
//! 长命令不必阻塞 loop：spawn 后立即返回
//! task_id，完成时经通知管线注入所属会话。

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

use crate::agent::tasks::{TaskGuard, TaskKind, TaskRegistry, TaskSpawn, TaskStatus};
use crate::agent::tools::shell_ops::build_shell_command;

/// 终态登记行保留条数上限（防无限增长；最旧的先出，输出文件一并清理）
const MAX_TERMINAL_TASKS: usize = 20;
/// 完成通知里携带的输出尾部长度
const NOTICE_TAIL_CHARS: usize = 2000;
/// 终止/失败后排干管道的等待上限（孙进程继承管道写端不肯退时，别挂住收尾）
const PIPE_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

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
        Self { registry, db: None }
    }

    /// 注入持久登记目标（daemon 构造期、Arc 化之前调用一次）
    pub fn set_db(&mut self, db: crate::repo::Db) {
        self.db = Some(db);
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

        tokio::spawn(async move {
            // 输出聚合 + 增量落盘：两条管道的字节流汇入这里，文件随产出
            // 增量可读（task_output 运行中就能读）。前台任务转后台前不落盘：
            // 等待期内快速完成的命令不产生输出文件（既有不变量）
            let sink = Arc::new(Mutex::new(OutputSink::new(out_path.clone())));
            if foreground.is_none() {
                sink.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .ensure_streaming();
            }

            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(e) => {
                    // 起进程就失败：没有管道输出，失败说明直接进文件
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
                    sink.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_notice(&format!(
                            "Background task failed: {command}\n\nReason:\n{reason}"
                        ));
                    settle_db(&db, &task_id, "failed", &reason);
                    prune_background_tasks(&registry, &db, &session_id);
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
                sink.clone(),
                foreground.clone(),
            ));
            let stderr_task = tokio::spawn(drain_pipe(
                child.stderr.take().expect("stderr piped in launch"),
                StreamTag::Stderr,
                sink.clone(),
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
                        // 纯后台/已转后台只出尾部，不整段拷贝
                        let waiter_alive = foreground
                            .as_ref()
                            .is_some_and(|h| !h.is_background());
                        let (tail, stdout_text, stderr_text) = {
                            let s = sink.lock().unwrap_or_else(|e| e.into_inner());
                            let tail = s.tail_text(NOTICE_TAIL_CHARS);
                            if waiter_alive {
                                (tail, s.stdout_text(), s.stderr_text())
                            } else {
                                (tail, String::new(), String::new())
                            }
                        };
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
                            output: foreground_output(exit_code, &stdout_text, &stderr_text),
                            notice: format!(
                                "Background task completed (exit {}): {}\n\nOutput tail:\n{}",
                                exit_text, command, tail,
                            ),
                            notify_after_waiter_drops: true,
                        }) {
                            return;
                        }
                        // 兜底落盘：运行中已流式写全；这里补齐空输出（保证文件
                        // 存在可读）与前台转后台场景的历史字节
                        sink.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .ensure_streaming();
                        insert_db(&db, &task_id, &session_id, &owner, &summary, &started_at);
                        settle_db(&db, &task_id, "done", &format!("exit {exit_text}"));
                        prune_background_tasks(&registry, &db, &session_id);
                    }
                    Err(reason) => {
                        // wait 失败：同样限时排干
                        let reason_for_status = reason.clone();
                        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stdout_task).await;
                        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, stderr_task).await;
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
                        // 失败说明连同此前部分输出留在文件（时间序一体）
                        sink.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push_notice(&format!("Background task failed: {command}\n\nReason:\n{reason}"));
                        settle_db(&db, &task_id, "failed", &reason);
                        prune_background_tasks(&registry, &db, &session_id);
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
                    sink.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_notice("terminated by user");
                    settle_db(&db, &task_id, "cancelled", "terminated by user");
                    prune_background_tasks(&registry, &db, &session_id);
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
                    sink.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_notice("cancelled: session destroyed");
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
struct OutputSink {
    path: PathBuf,
    /// 已开始落盘（打开追加句柄、补写历史字节）。一旦打开不再关闭
    streaming: bool,
    file: Option<std::fs::File>,
    /// chrono 中已写入文件的字节数
    written: usize,
    chrono: Vec<u8>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl OutputSink {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            streaming: false,
            file: None,
            written: 0,
            chrono: Vec::new(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    /// 一块输出到达：进时间序与所属分流；已落盘则顺带写文件
    fn push(&mut self, tag: StreamTag, bytes: &[u8]) {
        self.chrono.extend_from_slice(bytes);
        match tag {
            StreamTag::Stdout => self.stdout.extend_from_slice(bytes),
            StreamTag::Stderr => self.stderr.extend_from_slice(bytes),
        }
        if self.streaming {
            self.flush_new();
        }
    }

    /// 终态说明（失败原因 / 终止标记）：只进时间序文件，不进分流副本
    ///（前台回传不该看到系统文字）；已有部分输出时换行隔开
    fn push_notice(&mut self, text: &str) {
        self.ensure_streaming();
        if !self.chrono.is_empty() {
            self.chrono.push(b'\n');
        }
        self.chrono.extend_from_slice(text.as_bytes());
        self.chrono.push(b'\n');
        self.flush_new();
    }

    /// 开始（或确认）落盘：建目录、开追加句柄、补写历史字节。幂等。
    /// 目录/文件打不开只 warn——输出文件是尽力而为的附属品，不挡任务本体
    fn ensure_streaming(&mut self) {
        if self.streaming {
            return;
        }
        if let Some(parent) = self.path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            tracing::warn!("后台任务输出目录创建失败: {e}");
            return;
        }
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(file) => {
                self.file = Some(file);
                self.streaming = true;
                self.flush_new();
            }
            Err(e) => tracing::warn!("后台任务输出文件打开失败: {e}"),
        }
    }

    /// 把 chrono 中未写的字节追进文件
    fn flush_new(&mut self) {
        let Some(file) = &mut self.file else { return };
        let pending = &self.chrono[self.written..];
        if let Err(e) = file.write_all(pending) {
            tracing::warn!("后台任务输出落盘失败: {e}");
            return;
        }
        self.written = self.chrono.len();
    }

    /// 时间序全文的尾部 max_chars 个字符（完成通知用）。按最坏 4 字节/字符
    /// 从尾部粗切再对齐 UTF-8 边界——不整段物化
    fn tail_text(&self, max_chars: usize) -> String {
        let mut start = self.chrono.len().saturating_sub(max_chars * 4);
        // 切点落在多字节字符中间时前移到字符边界（跳过续字节）
        while start < self.chrono.len() && self.chrono[start] & 0xC0 == 0x80 {
            start += 1;
        }
        tail_chars(&String::from_utf8_lossy(&self.chrono[start..]), max_chars)
    }

    /// stdout 全文（lossy；前台回传按流分段用）
    fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// stderr 全文（lossy；前台回传按流分段用）
    fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// 读一条管道到 EOF，字节块推进聚合态。前台任务在转后台后的第一个
/// 字节块到达时补开落盘（等待期内的字节由 ensure 一次性补写）
async fn drain_pipe<R: tokio::io::AsyncRead + Unpin>(
    mut pipe: R,
    tag: StreamTag,
    sink: Arc<Mutex<OutputSink>>,
    handoff: Option<Arc<ForegroundHandoff>>,
) {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 8192];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut sink = sink.lock().unwrap_or_else(|e| e.into_inner());
                if !sink.streaming && handoff.as_ref().is_none_or(|h| h.is_background()) {
                    sink.ensure_streaming();
                }
                sink.push(tag, &buf[..n]);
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
        "failed" => crate::agent::tasks::TaskStatus::Failed(
            row.outcome_summary
                .clone()
                .unwrap_or_else(|| "unknown failure".into()),
        ),
        "interrupted" => crate::agent::tasks::TaskStatus::Failed(
            row.outcome_summary
                .clone()
                .unwrap_or_else(|| "daemon restarted".into()),
        ),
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
            OutputSink::new(path).push_notice("ok");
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
            if let Ok(text) = std::fs::read_to_string(&path)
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
        let _ = std::fs::remove_file(&path);
    }

    /// OutputSink 账目：时间序与分流各自记账、终态说明不进分流、
    /// ensure 幂等（重复调用不重复写）
    #[test]
    fn output_sink_keeps_streams_and_notice_separate() {
        let dir = std::env::temp_dir().join(format!("wem-sink-{}", uuid::Uuid::new_v4()));
        let path = dir.join("out.txt");
        let mut sink = OutputSink::new(path.clone());

        // 未落盘阶段也能先聚合（前台等待期）
        sink.push(StreamTag::Stdout, b"out-1 ");
        sink.push(StreamTag::Stderr, b"err-1 ");
        sink.ensure_streaming(); // 补写历史字节
        sink.push(StreamTag::Stdout, b"out-2");
        sink.push_notice("terminated by user");

        let file = std::fs::read_to_string(&path).expect("文件应已写出");
        assert_eq!(file, "out-1 err-1 out-2\nterminated by user\n");
        assert_eq!(sink.stdout, b"out-1 out-2".to_vec());
        assert_eq!(sink.stderr, b"err-1 ".to_vec());

        // 幂等：重复 ensure 不产生重复内容
        sink.ensure_streaming();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), file);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
