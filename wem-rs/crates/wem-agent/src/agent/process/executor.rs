//! ProcessExecutor — 后台命令的执行器：起进程、收输出、报终态
//!
//! 框架（wem-agent-core 的 background）管登记、终态防护、通知、输出预算、
//! 时限与交接；这里只管执行——起进程、把两条管道推进输出通道、在进程结束时
//! 向 guard 报终态。监视循环的五个终态分支（起失败 / wait 失败 / 正常完成 /
//! 终止 / 作用域销毁）在框架的 BackgroundFinalizer 汇合，分支里只留差异。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::agent::shell::{TerminalCleaner, build_shell_command};
use crate::agent::tasks::output_sources::{FileOutput, TokenStop};
use crate::repo::background_repo::BackgroundTaskRow;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use wem_agent_core::agent::background::{
    BackgroundError, BackgroundExecutor, BackgroundFailureReason, BackgroundFinalize,
    BackgroundFinalizer, BackgroundHandle, BackgroundHandoff, BackgroundKind, BackgroundLedger,
    BackgroundNotifier, BackgroundSpawn, BackgroundStatus, BackgroundTask, OutputChannel,
    OutputStream, PersistedIdentity, PersistedOutcome, drain_pipe, drain_to_end, handoff_output,
    insert_running,
};

/// 完成通知里携带的输出尾部长度
const NOTICE_TAIL_CHARS: usize = 2000;
/// 落定后排空管道的等待上限。进程退了不等于管道到头——它派生的孙进程可能
/// 还攥着 stdout/stderr 写端（npx → node、cmd /c 的常见形态），EOF 永不到来。
/// 到点就带着已收到的部分收尾，别为一条再也读不到输出的管道把收尾挂住
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// 排空超时补进输出文件的说明：时间序里要留下「这里以后还可能有字节」的事实
const DRAIN_TRUNCATED_NOTE: &str = "（进程已退出，剩余输出未取完，已截断）";

// ─── 退出事实 ──────────────────────────────────────────────────

/// 进程退出码。被信号杀死时按 shell 惯例折成 128+信号号（SIGTERM → 143）：
/// 「拿不到退出码」与「被信号杀死」是两件事，只有后者能给出码，
/// None 因此只剩「真的没有」一种含义
fn exit_code_of(status: &std::process::ExitStatus) -> Option<i32> {
    if let Some(code) = status.code() {
        return Some(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        return status.signal().map(|signal| 128 + signal);
    }
    #[cfg(not(unix))]
    None
}

/// 起进程失败时的终态与交回前台的正文。io 的 NotFound（系统里找不到这条命令）
/// 按 shell 惯例算退出码 127——模型看到的形状与命令真跑起来后返回 127 一致；
/// 其余 io 错误（权限、资源耗尽）仍是执行失败，不假装有个退出码
fn spawn_failure(
    error: &std::io::Error,
    reason: &str,
    command: &str,
) -> (BackgroundStatus, String) {
    if error.kind() == std::io::ErrorKind::NotFound {
        (
            BackgroundStatus::Done { exit: Some(127) },
            format!("command not found: {command}"),
        )
    } else {
        (
            BackgroundStatus::Failed(BackgroundFailureReason::command(reason)),
            format!("Background command failed: {reason}"),
        )
    }
}

/// 后台命令的输出文件：会话数据目录下 agents/<agent_id>/tools/bg-<id>.txt
///（与工具超大输出落盘同一处，重启后路径仍有效）。布局是业务的，框架不认识
pub fn output_path_for(scope_id: &str, agent_id: &str, id: &str) -> PathBuf {
    wem_layout::session_dir(scope_id)
        .join("agents")
        .join(agent_id)
        .join("tools")
        .join(format!("bg-{id}.txt"))
}

/// 进程作业的载荷：执行器自己解释，框架不看内容
pub struct ProcessPayload {
    pub command: String,
    pub working_dir: PathBuf,
    /// 周期进度上报间隔（None = 不报）
    pub report_every: Option<Duration>,
}

/// 前台命令交给调用方的句柄：框架的完成通道 + 进程作业自己的身份
///（转后台补持久登记时要写摘要、发起者与开始时刻）
pub struct ProcessTask {
    pub task_id: String,
    pub completion: oneshot::Receiver<wem_agent_core::agent::background::BackgroundCompletion>,
    command: String,
    summary: Option<String>,
    agent_id: String,
    started_at: String,
    handoff: Arc<BackgroundHandoff>,
}

/// 作用域私有的进程执行器：执行体 + 持久出口；状态与令牌在框架的登记表
pub struct ProcessExecutor {
    registry: Arc<wem_agent_core::agent::background::BackgroundRegistry>,
    scope_id: String,
    /// 持久登记（None = 测试态，内存自足）
    ledger: Option<Arc<dyn BackgroundLedger>>,
    /// 本作用域的后台执行任务 + 关闭标记。销毁时必须等它们全部收尾；
    /// 只关闭、不取走（取走会让后续 spawn 新建一个挡不住新任务的表）。
    /// 「是否已关闭」与收编在同一把锁里判读：spawn 与 shutdown 交错时，
    /// 不会出现「关闭之后又起一个没人等的任务」
    gate: Mutex<TrackerGate>,
}

struct TrackerGate {
    tracker: TaskTracker,
    closed: bool,
}

struct ProcessLaunch {
    payload: ProcessPayload,
    summary: Option<String>,
    agent_id: String,
    scope_cancel: CancellationToken,
    /// 交接状态机 + 它的接收端（前台方式起的作业才有）
    handoff: Option<(
        Arc<BackgroundHandoff>,
        oneshot::Receiver<wem_agent_core::agent::background::BackgroundCompletion>,
    )>,
}

impl ProcessExecutor {
    pub fn new(
        scope_id: String,
        registry: Arc<wem_agent_core::agent::background::BackgroundRegistry>,
        ledger: Option<Arc<dyn BackgroundLedger>>,
    ) -> Self {
        Self {
            registry,
            scope_id,
            ledger,
            gate: Mutex::new(TrackerGate {
                tracker: TaskTracker::new(),
                closed: false,
            }),
        }
    }

    /// 收编一个后台执行任务。返回 false = 执行器已关闭（作用域销毁中），
    /// 调用方必须自己把刚登记的登记行收尾，别留一条永远 running 的幽灵行
    fn spawn_task<F>(&self, task: F) -> bool
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if gate.closed {
            tracing::warn!("后台任务执行器已关闭（作用域销毁中），拒绝新任务");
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
    pub fn restore_history(&self, rows: &[BackgroundTaskRow]) {
        let registry = self.registry.clone();
        for row in rows {
            if registry.find(&row.id).is_some() {
                continue;
            }
            let path = output_path_for(&self.scope_id, &row.origin_agent, &row.id);
            let updated_at = row
                .settled_at
                .clone()
                .unwrap_or_else(|| row.started_at.clone());
            registry.register(BackgroundTask {
                id: row.id.clone(),
                agent_id: row.origin_agent.clone(),
                kind: BackgroundKind::background_command(),
                summary: row.summary.clone(),
                status: crate::agent::tasks::TaskLedger::restored_status(row),
                output: Some(Arc::new(FileOutput::new(path))),
                stop: None,
                started_at: row.started_at.clone(),
                updated_at,
            });
        }
    }

    /// 后台执行命令：起进程立即返回 task_id。输出写会话数据目录；完成时经
    /// 通知管线送回发起 agent。终态的落定走 guard（CAS：用户先终止的话
    /// 自然完成的写被拒绝、不发通知）
    /// summary：界面上这条任务的摘要（模型给的一句话说明优先；None = 用命令串）
    /// report_every：按此周期把「已运行时长 + 输出尾部」作为进度通知送回
    /// 发起 agent（None = 不报）。只在有新增输出时发——没有动静的任务
    /// 不需要报「还是没动静」
    pub fn spawn_with_report(
        &self,
        command: String,
        summary: Option<String>,
        agent_id: String,
        working_dir: &std::path::Path,
        scope_cancel: CancellationToken,
        report_every: Option<Duration>,
    ) -> String {
        self.launch(ProcessLaunch {
            payload: ProcessPayload {
                command,
                working_dir: working_dir.to_path_buf(),
                report_every,
            },
            summary,
            agent_id,
            scope_cancel,
            handoff: None,
        })
        .task_id
    }

    /// 以前台方式启动：调用方先等 completion；超时放弃等待后，
    /// 同一条任务继续运行，完成时走统一通知管线。
    pub fn spawn_for_foreground(
        &self,
        command: String,
        summary: Option<String>,
        agent_id: String,
        working_dir: &std::path::Path,
        scope_cancel: CancellationToken,
    ) -> ProcessTask {
        let started_at = crate::time::now_iso();
        let persisted_command = command.clone();
        let persisted_summary = summary.clone();
        let persisted_agent = agent_id.clone();
        let (completion_tx, completion_rx) = oneshot::channel();
        let handoff = Arc::new(BackgroundHandoff::new(completion_tx));
        let handle = self.launch(ProcessLaunch {
            payload: ProcessPayload {
                command,
                working_dir: working_dir.to_path_buf(),
                // 前台等待期内命令的输出直接作为工具结果回传，再报一遍进度是重复信息
                report_every: None,
            },
            summary,
            agent_id,
            scope_cancel,
            handoff: Some((handoff.clone(), completion_rx)),
        });
        ProcessTask {
            task_id: handle.task_id,
            completion: handle.completion.expect("前台作业的句柄必有完成通道"),
            command: persisted_command,
            summary: persisted_summary,
            agent_id: persisted_agent,
            started_at,
            handoff,
        }
    }

    /// 前台等待超时后调用。返回 true 表示完成结果已经抢先交回前台；
    /// false 表示同一任务已转为后台任务并补写持久登记。
    pub fn promote_to_background(&self, task: &ProcessTask) -> bool {
        if task.handoff.promote() {
            return true;
        }
        insert_running(
            &self.ledger,
            PersistedIdentity {
                id: &task.task_id,
                scope_id: &self.scope_id,
                owner: &task.agent_id,
                summary: task.summary.as_deref().unwrap_or(&task.command),
                started_at: &task.started_at,
            },
        );
        false
    }

    fn launch(&self, launch: ProcessLaunch) -> BackgroundHandle {
        let ProcessLaunch {
            payload:
                ProcessPayload {
                    command,
                    working_dir,
                    report_every,
                },
            summary,
            agent_id,
            scope_cancel,
            handoff,
        } = launch;
        let (handoff, completion_rx) = match handoff {
            Some((state, rx)) => (Some(state), Some(rx)),
            None => (None, None),
        };
        // 监视任务拿走 handoff；句柄这边留一份
        let handle_handoff = handoff.clone();
        let scope_id = self.scope_id.clone();
        // 出生后 id 才有，输出源给定位闭包（读法 = 读落盘文件）
        let output_scope = scope_id.clone();
        let output_owner = agent_id.clone();
        let task_token = CancellationToken::new();
        let stop_token = task_token.clone();
        let summary = summary.unwrap_or_else(|| command.clone());
        let guard = self.registry.clone().spawn(BackgroundSpawn {
            agent_id: agent_id.clone(),
            kind: BackgroundKind::background_command(),
            summary: summary.clone(),
            output: Some(Arc::new(move |id: &str| {
                Arc::new(FileOutput::new(output_path_for(
                    &output_scope,
                    &output_owner,
                    id,
                )))
            })),
            stop: Some(Arc::new(TokenStop::new(stop_token))),
            deadline: None,
        });
        let out_path = output_path_for(&scope_id, &agent_id, &guard.id);
        let started_at = crate::time::now_iso();
        // 前台任务在等待期内不落库：转后台时才补登记（promote_to_background）
        if handoff.is_none() {
            insert_running(
                &self.ledger,
                PersistedIdentity {
                    id: &guard.id,
                    scope_id: &scope_id,
                    owner: &agent_id,
                    summary: &summary,
                    started_at: &started_at,
                },
            );
        }
        let ledger = self.ledger.clone();

        let mut cmd = build_shell_command(&command, &working_dir);
        // kill_on_drop：取消分支显式 start_kill，kill_on_drop 兜底
        // （整个监视任务被丢弃时 child 随之 drop 被杀，不留孤儿进程）
        cmd.kill_on_drop(true);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let task_id = guard.id.clone();
        let registry = self.registry.clone();
        let task_id_ret = guard.id.clone();
        // 终态收尾的共享上下文：五个终态分支在 BackgroundFinalizer::settle 汇合，
        // 分支里只留差异（杀进程、终态、文案）
        let finalizer = BackgroundFinalizer {
            registry: registry.clone(),
            ledger: ledger.clone(),
            task_id: task_id.clone(),
            scope_id: scope_id.clone(),
            owner: agent_id.clone(),
            summary: summary.clone(),
            started_at: started_at.clone(),
        };
        // 进模型的文本视图洗掉终端转义；落盘文件是原始字节
        let cleaner: wem_agent_core::agent::background::OutputCleaner =
            Arc::new(|text: &str| TerminalCleaner::clean(text));
        let channel = OutputChannel::new(
            Arc::new(crate::agent::process::output_store::FileOutputStore::new(
                out_path,
            )),
            cleaner,
            handoff.clone(),
        );
        let started = self.spawn_task(async move {
            // 输出聚合状态由异步锁串行推进；文件句柄是 tokio::fs::File，
            // 磁盘写入不占 tokio worker。内存聚合仍有界，等待写盘自然对
            // 管道施加背压。前台任务转后台前不落盘：等待期内快速完成的
            // 命令不产生输出文件（既有不变量）。
            if handoff.is_none() {
                channel.ensure_streaming().await;
            }

            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(e) => {
                    // 起进程就失败：没有管道输出，失败说明直接进文件。
                    // 系统里找不到这条命令时按 shell 惯例给退出码 127（见
                    // spawn_failure），其余 io 错误算执行失败
                    let reason = format!("spawn failed: {e}");
                    let (status, text) = spawn_failure(&e, &reason, &command);
                    let notice = format!("Background task failed: {command}\n\nReason:\n{reason}");
                    if finalizer
                        .settle(
                            &channel.shared(),
                            BackgroundFinalize {
                                guard,
                                handoff: handoff.as_ref(),
                                status: status.clone(),
                                output: text,
                                notice: notice.clone(),
                                notify_after_waiter_drops: true,
                            },
                            Some(&notice),
                            PersistedOutcome::from_status(&status),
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
                OutputStream::Stdout,
                channel.clone(),
            ));
            let stderr_task = tokio::spawn(drain_pipe(
                child.stderr.take().expect("stderr piped in launch"),
                OutputStream::Stderr,
                channel.clone(),
            ));
            // 两个读取任务留在手里：前台交接要等它们读到上限，落定之后还要
            // 用它们排空剩下的输出
            let mut readers = [stdout_task, stderr_task];

            // 周期进度独立成任务：与读管道同理——它没有「完成」语义，进程
            // 活着就该按拍报，不参与 select 的终态竞争。句柄随本任务结束
            // drop（RAII 停拍），否则任务收尾后它还会继续往上下文里发进度
            let ticker = BackgroundNotifier::start(
                report_every,
                channel.clone(),
                registry.clone(),
                agent_id.clone(),
                task_id.clone(),
            );

            tokio::select! {
                o = async { child.wait().await.map_err(|e| format!("wait failed: {e}")) } => match o {
                    Ok(status) => {
                        let exit_code = exit_code_of(&status);
                        // 前台等待者还在等结果：工具结果就是这次命令的输出，得先
                        // 把管道读到上限（读不到 EOF 就带上已收到的部分）。后台
                        // 路径相反——进程退出即落定，管道交给落定之后去排空
                        if handoff.as_ref().is_some_and(|h| !h.is_background()) {
                            drain_to_end(&mut readers, PIPE_DRAIN_TIMEOUT).await;
                            // 全文只在等待者还可能收时才物化（回传按流分段）
                            let (stdout_text, stderr_text) = channel.stream_texts().await;
                            // 先原子尝试交回前台。等待期内尚未开输出文件，快速
                            // 命令直接返回时也不物化附属文件。交接失败（已转后台
                            // / 接收端消失）才进入后台持久化与失败判定
                            let direct_status = BackgroundStatus::Done { exit: exit_code };
                            if handoff.as_ref().is_some_and(|handoff| {
                                handoff.complete(
                                    direct_status.clone(),
                                    handoff_output(&stdout_text, &stderr_text),
                                )
                            }) {
                                guard.settle(direct_status);
                                registry.remove_task(&task_id);
                                return;
                            }
                        }

                        // 进程已退出 = 落定时刻。先把已收到的输出写进文件：落定
                        // 之后通知就发出去了，读侧可能立刻来读，文件里得是落定
                        // 前的全部内容。writer 不在这里封闭——落定之后仍在到达
                        // 的字节还要落盘（见本分支末尾的排空）
                        channel.ensure_streaming().await;
                        let (tail, write_error) =
                            (channel.tail_text(NOTICE_TAIL_CHARS).await, channel.write_error().await);
                        let exit_text = exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "unknown".into());
                        let (task_status, notice) = if let Some(error) = write_error.clone() {
                            (
                                BackgroundStatus::Failed(
                                    BackgroundFailureReason::output_persistence(error.clone()),
                                ),
                                format!(
                                    "Background task completed (exit {}): {}\n\nOutput persistence failed:\n{}",
                                    exit_text, command, error,
                                ),
                            )
                        } else {
                            (
                                BackgroundStatus::Done { exit: exit_code },
                                format!(
                                    "Background task completed (exit {}): {}\n\nOutput tail:\n{}",
                                    exit_text, command, tail,
                                ),
                            )
                        };
                        let persisted = PersistedOutcome::from_status(&task_status);
                        finalizer
                            .settle(
                                &channel.shared(),
                                BackgroundFinalize {
                                    guard,
                                    // 前台交接已在上面原子尝试过，回落恒按后台收尾
                                    handoff: None,
                                    status: task_status,
                                    output: String::new(),
                                    notice,
                                    notify_after_waiter_drops: true,
                                },
                                // epilogue = None：没有要追加的输出说明；
                                // writer 留到排空之后再封闭
                                None,
                                persisted,
                                true,
                            )
                            .await;
                        // 落定之后：停拍进度（任务已经结束，别再报「还在动」），
                        // 再排空剩下的输出。孙进程攥着写端时最多等到上限，到点
                        // 就在输出里补一条截断说明，然后封闭 writer
                        drop(ticker);
                        let truncated = drain_to_end(&mut readers, PIPE_DRAIN_TIMEOUT).await;
                        if truncated {
                            channel.push_notice(DRAIN_TRUNCATED_NOTE).await;
                        }
                        channel.close().await;
                        let late_error = channel.write_error().await;
                        // 落定之后才失败的写入改不了终态（登记行已经终态），至少留痕
                        if let Some(error) = late_error
                            && write_error.is_none()
                        {
                            tracing::warn!(
                                task_id = %task_id,
                                %error,
                                "后台任务落定后输出落盘失败，输出文件不完整"
                            );
                        }
                    }
                    Err(reason) => {
                        // wait 失败：进程状态拿不到，同样限时排干再落定
                        let _ = drain_to_end(&mut readers, PIPE_DRAIN_TIMEOUT).await;
                        let failure = BackgroundFailureReason::command(reason.clone());
                        let notice = format!("Background task failed: {command}\n\nReason:\n{reason}");
                        if finalizer
                            .settle(
                                &channel.shared(),
                                BackgroundFinalize {
                                    guard,
                                    handoff: handoff.as_ref(),
                                    status: BackgroundStatus::Failed(failure.clone()),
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
                    let _ = drain_to_end(&mut readers, PIPE_DRAIN_TIMEOUT).await;
                    // 这是 select 分支的末尾，落定之后本就无事可做：settle 的
                    // 布尔返回值没有第二个用处，不写成 if ... { return; }
                    finalizer
                        .settle(
                            &channel.shared(),
                            BackgroundFinalize {
                                guard,
                                handoff: handoff.as_ref(),
                                status: BackgroundStatus::Cancelled,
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
                _ = scope_cancel.cancelled() => {
                    // 作用域销毁：任务随作用域终止（杀进程），不通知（无处可送）；
                    // 也不做终态淘汰——登记行随作用域一起走
                    let _ = child.start_kill();
                    let _ = drain_to_end(&mut readers, PIPE_DRAIN_TIMEOUT).await;
                    // 同上：分支末尾，落定即收工
                    finalizer
                        .settle(
                            &channel.shared(),
                            BackgroundFinalize {
                                guard,
                                handoff: handoff.as_ref(),
                                status: BackgroundStatus::Cancelled,
                                output: "Command cancelled".to_string(),
                                notice: String::new(),
                                notify_after_waiter_drops: false,
                            },
                            Some("cancelled: scope destroyed"),
                            Some(PersistedOutcome::Cancelled("scope destroyed".into())),
                            false,
                        )
                        .await;
                }
            }
        });

        if !started {
            // 执行器已关闭（作用域销毁中）：执行体没跑起来，刚登记的 Running 行必须自己收尾，
            // 否则 task_list 里留一条永远 running 的幽灵行，持久行也停在 running
            self.registry.remove_task(&task_id_ret);
            wem_agent_core::agent::background::settle_row(
                &self.ledger,
                &task_id_ret,
                &PersistedOutcome::Cancelled("scope closing".into()),
            );
        }
        // 没有交接的后台作业：句柄里既无完成通道也无交接（结果走通知管线）
        BackgroundHandle {
            task_id: task_id_ret,
            completion: completion_rx,
            handoff: handle_handoff,
        }
    }
}

/// 框架契约：起（foreground 的 spec 走交接）与停（停止入口已在出生时声明）
#[async_trait::async_trait]
impl BackgroundExecutor for ProcessExecutor {
    async fn start(
        &self,
        spec: wem_agent_core::agent::background::BackgroundSpec,
        cancel: CancellationToken,
    ) -> Result<BackgroundHandle, BackgroundError> {
        let payload = spec
            .payload
            .downcast_ref::<ProcessPayload>()
            .ok_or_else(|| BackgroundError::new("payload 不是 ProcessPayload"))?;
        let handoff = spec.foreground.then(|| {
            let (tx, rx) = oneshot::channel();
            (Arc::new(BackgroundHandoff::new(tx)), rx)
        });
        let handle = self.launch(ProcessLaunch {
            payload: ProcessPayload {
                command: payload.command.clone(),
                working_dir: payload.working_dir.clone(),
                report_every: payload.report_every,
            },
            summary: Some(spec.summary.clone()),
            agent_id: spec.owner.clone(),
            scope_cancel: cancel,
            handoff,
        });
        Ok(handle)
    }

    fn supports_handoff(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::sessions::notice_bus::NoticeBus;

    /// 被测命令的工作目录：独占一份（并行用例不会在同一目录里互相覆盖），
    /// 随返回值删除——必须绑到变量上活到用例结尾
    fn work_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("系统临时目录不可用")
    }

    /// 测试执行器：登记表 + 收件箱 + 可选的内存库
    fn executor(
        scope: String,
        ledger: Option<Arc<dyn BackgroundLedger>>,
    ) -> (
        Arc<ProcessExecutor>,
        Arc<wem_agent_core::agent::background::BackgroundRegistry>,
        Arc<NoticeBus>,
    ) {
        let bus = Arc::new(NoticeBus::new(scope.clone()));
        let registry = Arc::new(wem_agent_core::agent::background::BackgroundRegistry::new(
            Arc::new(|| {}),
            bus.clone(),
            Arc::new(crate::agent::sessions::prompt_text::DefaultPrompt),
        ));
        let executor = Arc::new(ProcessExecutor::new(scope, registry.clone(), ledger));
        (executor, registry, bus)
    }

    fn echo_ok() -> &'static str {
        if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        }
    }

    /// 起进程失败分两类：系统里没有这条命令 → 退出码 127（shell 惯例，
    /// 模型看到的形状与命令真跑起来返回 127 一致）；其他 io 错误 → 执行失败
    #[test]
    fn spawn_failure_reports_127_for_a_missing_command() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let (status, text) = spawn_failure(&missing, "spawn failed: not found", "gh auth status");
        assert_eq!(text, "command not found: gh auth status");
        assert!(matches!(status, BackgroundStatus::Done { exit: Some(127) }));

        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let (status, text) = spawn_failure(&denied, "spawn failed: denied", "gh auth status");
        assert!(matches!(status, BackgroundStatus::Failed(_)));
        assert_eq!(text, "Background command failed: spawn failed: denied");
    }

    /// 出生通道视角：spawn 登记、完成落定（状态只在登记表一份）
    #[tokio::test]
    async fn spawn_registers_in_task_registry() {
        crate::tests::init_test_data_root();
        let (mgr, registry, bus) = executor(crate::tests::unique_session_id("spawn"), None);
        let mut rx = bus.take_receiver().await.unwrap();
        let dir = work_dir();
        mgr.spawn_with_report(
            echo_ok().to_string(),
            None,
            "sub-worker".into(),
            dir.path(),
            CancellationToken::new(),
            None,
        );

        // 出生即登记
        let list = registry.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].agent_id, "sub-worker");
        assert_eq!(list[0].kind, BackgroundKind::background_command());
        assert!(matches!(list[0].status, BackgroundStatus::Running));

        let done = tokio::time::timeout(Duration::from_secs(30), rx.recv())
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
            matches!(list[0].status, BackgroundStatus::Done { .. }),
            "status = {:?}",
            list[0].status
        );
    }

    /// 前台等待者放弃后，同一任务完成时回到后台通知路径。
    #[tokio::test]
    async fn foreground_task_notifies_after_waiter_drops() {
        crate::tests::init_test_data_root();
        let (mgr, _registry, bus) = executor(crate::tests::unique_session_id("foreground"), None);
        let mut rx = bus.take_receiver().await.unwrap();
        let dir = work_dir();
        let task = mgr.spawn_for_foreground(
            echo_ok().to_string(),
            None,
            "main".into(),
            dir.path(),
            CancellationToken::new(),
        );
        drop(task.completion);

        let done = tokio::time::timeout(Duration::from_secs(30), rx.recv())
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

    #[tokio::test]
    async fn quick_foreground_command_does_not_create_persistent_task() {
        crate::tests::init_test_data_root();
        let session = crate::tests::unique_session_id("quick");
        let db = wem_db::init_memory_db();
        let (manager, registry, _bus) = executor(
            session.clone(),
            Some(Arc::new(crate::agent::tasks::TaskLedger::new(
                db.clone(),
                session.clone(),
            ))),
        );
        let dir = work_dir();
        let task = manager.spawn_for_foreground(
            echo_ok().to_string(),
            Some("快速命令".to_string()),
            "main".to_string(),
            dir.path(),
            CancellationToken::new(),
        );
        let output_path = output_path_for(&session, "main", &task.task_id);
        let completion = tokio::time::timeout(Duration::from_secs(30), task.completion)
            .await
            .expect("command should finish")
            .expect("watcher should not stop");
        assert!(matches!(
            completion.status,
            BackgroundStatus::Done { exit: Some(0) }
        ));

        assert!(
            registry.list_for_agent("main").is_empty(),
            "快速命令不应留下任务行"
        );
        assert!(
            crate::repo::background_repo::list_by_session(&db, &session)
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
        crate::tests::init_test_data_root();
        let session = crate::tests::unique_session_id("promote");
        let db = wem_db::init_memory_db();
        let (manager, registry, _bus) = executor(
            session.clone(),
            Some(Arc::new(crate::agent::tasks::TaskLedger::new(
                db.clone(),
                session.clone(),
            ))),
        );
        let cmd = if cfg!(target_os = "windows") {
            "Start-Sleep -Seconds 15"
        } else {
            "sleep 15"
        };
        let dir = work_dir();
        let task = manager.spawn_for_foreground(
            cmd.to_string(),
            Some("慢命令".to_string()),
            "main".to_string(),
            dir.path(),
            CancellationToken::new(),
        );
        assert!(!manager.promote_to_background(&task));

        let rows = crate::repo::background_repo::list_by_session(&db, &session).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].summary, "慢命令");
        assert_eq!(rows[0].status, "running");

        let record = registry.find(&task.task_id).unwrap();
        let stop = record.stop.clone().expect("background task should stop");
        stop.stop().await;
    }

    /// 运行中的后台命令输出增量落盘：任务还挂着（sleep 未完）就能从
    /// 输出文件读到已产出部分——task_output 读的就是这个文件
    #[tokio::test]
    async fn running_background_output_is_readable_from_file() {
        crate::tests::init_test_data_root();
        let session = crate::tests::unique_session_id("stream");
        let (mgr, registry, _bus) = executor(session.clone(), None);
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output early; Start-Sleep -Seconds 30"
        } else {
            "echo early; sleep 30"
        };
        let token = CancellationToken::new();
        let dir = work_dir();
        let task_id = mgr.spawn_with_report(
            cmd.to_string(),
            None,
            "main".into(),
            dir.path(),
            token.clone(),
            None,
        );
        let path = output_path_for(&session, "main", &task_id);

        // 轮询等「early」落到文件（进程活着——sleep 30 远未到）
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut saw = false;
        while std::time::Instant::now() < deadline {
            if let Ok(text) = tokio::fs::read_to_string(&path).await
                && text.contains("early")
            {
                saw = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(saw, "任务运行中应能从落盘文件读到增量输出");

        // 收尾：停掉，别等 30 秒
        let record = registry.find(&task_id).expect("登记行还在");
        let stop = record.stop.clone().expect("后台任务应有停止入口");
        stop.stop().await;
        let _ = tokio::fs::remove_file(&path).await;
    }

    /// 落定以进程退出为准：命令自己退了，它派生的孙进程还攥着 stdout 写端
    /// （EOF 要等孙进程退才到），任务也不该挂在 Running 上等管道。
    ///
    /// 判定靠顺序而不是计时：完成通知到达时输出里还没有截断说明（说明排空
    /// 尚未发生），随后那条说明才出现（排空在落定之后进行、到点收工），
    /// 而落定前已写盘的输出始终读得到
    #[tokio::test]
    async fn settle_follows_process_exit_even_when_grandchild_holds_the_pipe() {
        crate::tests::init_test_data_root();
        let session = crate::tests::unique_session_id("pipe");
        let (mgr, registry, bus) = executor(session.clone(), None);
        let mut rx = bus.take_receiver().await.unwrap();
        // 孙进程继承 stdout 并活过排空上限：EOF 要等它自己退
        let cmd = if cfg!(target_os = "windows") {
            "Start-Process -FilePath powershell -NoNewWindow \
             -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 10'; \
             Write-Output early"
        } else {
            "sleep 10 & echo early"
        };
        let dir = work_dir();
        let task_id = mgr.spawn_with_report(
            cmd.to_string(),
            None,
            "main".into(),
            dir.path(),
            CancellationToken::new(),
            None,
        );

        // 上限只用来防挂（Windows 上解释器启动本身要一两秒），不排时序
        let done = tokio::time::timeout(Duration::from_secs(60), rx.recv())
            .await
            .expect("进程已退出就该落定，不该等管道 EOF")
            .expect("通道不该关闭");
        assert!(
            done.text.contains("Background task completed"),
            "notice: {}",
            done.text
        );
        assert!(
            matches!(
                registry.find(&task_id).map(|task| task.status.clone()),
                Some(BackgroundStatus::Done { .. })
            ),
            "进程退出即落终态"
        );

        let path = output_path_for(&session, "main", &task_id);
        let at_settle = tokio::fs::read_to_string(&path).await.unwrap_or_default();
        assert!(
            !at_settle.contains(DRAIN_TRUNCATED_NOTE),
            "落定时管道还没排空：{}",
            at_settle
        );

        // 排空在上限内读不到 EOF（孙进程攥着写端）→ 补截断说明并封闭文件
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let text = tokio::fs::read_to_string(&path).await.unwrap_or_default();
            if text.contains(DRAIN_TRUNCATED_NOTE) {
                assert!(
                    text.contains("early"),
                    "落定前已写盘的部分仍要读得到: {text}"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "排空超时应补一条截断说明，实际输出: {text}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = tokio::fs::remove_file(&path).await;
    }

    /// 关闭之后再 spawn 必须被拒：shutdown 取走 tracker 之后，
    /// 旧实现会新建一个没人等的 tracker，任务跑在 shutdown 视野之外
    #[tokio::test]
    async fn shutdown_waits_for_tasks_then_refuses_new_ones() {
        let (mgr, _registry, _bus) = executor(crate::tests::unique_session_id("shutdown"), None);
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = finished.clone();
        assert!(
            mgr.spawn_task(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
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
