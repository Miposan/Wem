//! 后台执行体 — 进程句柄与登记表生命周期的所有者
//!
//! 出生走统一通道（TaskRegistry::spawn）：登记、任务令牌、终态防护、
//! 通知、淘汰都在登记表那边；这里只管执行——起进程、收输出（增量落盘，
//! 运行中即可被 task_output 读到）、在进程结束时向 guard 报终态。
//! 长命令不必阻塞 loop：spawn 后立即返回 task_id，完成时进入所属 Session
//! 的通知管线。

use std::sync::{Arc, Mutex};

use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tokio_util::task::TaskTracker;

use crate::agent::shell::build_shell_command;
use crate::agent::tasks::{TaskFailureReason, TaskKind, TaskRegistry, TaskSpawn, TaskStatus};

use super::handoff::{ForegroundHandoff, ForegroundTask, foreground_output};
use super::notifier::BackgroundTicker;
use super::output::{OutputState, StreamTag, drain_pipe, drain_to_end, output_path_for};
use super::settle::{
    PersistedIdentity, PersistedOutcome, TaskFinalize, TaskFinalizer, insert_running,
    restored_status, settle_db,
};

/// 完成通知里携带的输出尾部长度
const NOTICE_TAIL_CHARS: usize = 2000;
/// 落定后排空管道的等待上限。进程退了不等于管道到头——它派生的孙进程可能
/// 还攥着 stdout/stderr 写端（npx → node、cmd /c 的常见形态），EOF 永不到来。
/// 到点就带着已收到的部分收尾，别为一条再也读不到输出的管道把收尾挂住
const PIPE_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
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
fn spawn_failure(error: &std::io::Error, reason: &str, command: &str) -> (TaskStatus, String) {
    if error.kind() == std::io::ErrorKind::NotFound {
        (
            TaskStatus::Done { exit: Some(127) },
            format!("command not found: {command}"),
        )
    } else {
        (
            TaskStatus::Failed(TaskFailureReason::command(reason)),
            format!("Background command failed: {reason}"),
        )
    }
}

/// Session 私有的后台任务管理器。
/// 执行体 + 持久层（background_tasks 表）；状态与令牌在本会话登记表
pub struct BackgroundExecutor {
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

impl BackgroundExecutor {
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
        let started_at = crate::time::now_iso();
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
        insert_running(
            &self.db,
            PersistedIdentity {
                id: &task.task_id,
                session_id: &self.session_id,
                owner: &task.agent_id,
                summary: task.summary.as_deref().unwrap_or(&task.command),
                started_at: &task.started_at,
            },
        );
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
        let started_at = crate::time::now_iso();
        // 前台任务在等待期内不落库：转后台时才补登记（promote_to_background）
        if foreground.is_none() {
            insert_running(
                &self.db,
                PersistedIdentity {
                    id: &guard.id,
                    session_id: &session_id,
                    owner: &owner,
                    summary: &summary,
                    started_at: &started_at,
                },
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
                    // 起进程就失败：没有管道输出，失败说明直接进文件。
                    // 系统里找不到这条命令时按 shell 惯例给退出码 127（见
                    // spawn_failure），其余 io 错误算执行失败
                    let reason = format!("spawn failed: {e}");
                    let (status, text) = spawn_failure(&e, &reason, &command);
                    let notice = format!("Background task failed: {command}\n\nReason:\n{reason}");
                    if finalizer
                        .settle(
                            &output,
                            TaskFinalize {
                                guard,
                                foreground: foreground.as_ref(),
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
            // 两个读取任务留在手里：前台交接要等它们读到上限，落定之后还要
            // 用它们排空剩下的输出
            let mut readers = [stdout_task, stderr_task];

            // 周期进度独立成任务：与读管道同理——它没有「完成」语义，进程
            // 活着就该按拍报，不参与 select 的终态竞争。句柄随本任务结束
            // drop（RAII 停拍），否则任务收尾后它还会继续往上下文里发进度
            let ticker = BackgroundTicker::start(
                report_every,
                output.clone(),
                registry.clone(),
                owner.clone(),
                task_id.clone(),
            );

            tokio::select! {
                o = async { child.wait().await.map_err(|e| format!("wait failed: {e}")) } => match o {
                    Ok(status) => {
                        let exit_code = exit_code_of(&status);
                        // 前台等待者还在等结果：工具结果就是这次命令的输出，得先
                        // 把管道读到上限（读不到 EOF 就带上已收到的部分）。后台
                        // 路径相反——进程退出即落定，管道交给落定之后去排空
                        if foreground.as_ref().is_some_and(|h| !h.is_background()) {
                            drain_to_end(&mut readers, PIPE_DRAIN_TIMEOUT).await;
                            // 全文只在等待者还可能收时才物化（回传按流分段）
                            let (stdout_text, stderr_text) = {
                                let output = output.lock().await;
                                (output.stdout_text(), output.stderr_text())
                            };
                            // 先原子尝试交回前台。等待期内尚未开输出文件，快速
                            // 命令直接返回时也不物化附属文件。交接失败（已转后台
                            // / 接收端消失）才进入后台持久化与失败判定
                            let direct_status = TaskStatus::Done { exit: exit_code };
                            if foreground.as_ref().is_some_and(|handoff| {
                                handoff.complete(
                                    direct_status.clone(),
                                    foreground_output(&stdout_text, &stderr_text),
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
                        let (tail, write_error) = {
                            let mut output = output.lock().await;
                            // 后台任务必须留下可读文件；转后台前的历史字节由
                            // 有界内存快照补齐
                            output.ensure_streaming().await;
                            (output.tail_text(NOTICE_TAIL_CHARS), output.write_error.clone())
                        };
                        let exit_text = exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "unknown".into());
                        let (task_status, notice) = if let Some(error) = write_error.clone() {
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
                        let late_error = {
                            let mut output = output.lock().await;
                            if truncated {
                                output.push_notice(DRAIN_TRUNCATED_NOTE).await;
                            }
                            output.close().await;
                            output.write_error.clone()
                        };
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
                    let _ = drain_to_end(&mut readers, PIPE_DRAIN_TIMEOUT).await;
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
                    let _ = drain_to_end(&mut readers, PIPE_DRAIN_TIMEOUT).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 被测命令的工作目录：独占一份（并行用例不会在同一目录里互相覆盖），
    /// 随返回值删除——必须绑到变量上活到用例结尾
    fn work_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("系统临时目录不可用")
    }

    /// 起进程失败分两类：系统里没有这条命令 → 退出码 127（shell 惯例，
    /// 模型看到的形状与命令真跑起来返回 127 一致）；其他 io 错误 → 执行失败
    #[test]
    fn spawn_failure_reports_127_for_a_missing_command() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let (status, text) = spawn_failure(&missing, "spawn failed: not found", "gh auth status");
        assert_eq!(text, "command not found: gh auth status");
        assert!(matches!(status, TaskStatus::Done { exit: Some(127) }));

        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let (status, text) = spawn_failure(&denied, "spawn failed: denied", "gh auth status");
        assert!(matches!(status, TaskStatus::Failed(_)));
        assert_eq!(text, "Background command failed: spawn failed: denied");
    }

    /// 出生通道视角：spawn 登记、完成落定（状态只在登记表一份）
    #[tokio::test]
    async fn spawn_registers_in_task_registry() {
        crate::tests::init_test_data_root();
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let mgr =
            BackgroundExecutor::new(crate::tests::unique_session_id("spawn"), registry.clone());
        let mut rx = registry.take_receiver().await.unwrap();
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        };
        let dir = work_dir();
        mgr.spawn_with_report(
            cmd.to_string(),
            None,
            "sub-worker".into(),
            dir.path(),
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
        crate::tests::init_test_data_root();
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let mgr = BackgroundExecutor::new(
            crate::tests::unique_session_id("foreground"),
            registry.clone(),
        );
        let mut rx = registry.take_receiver().await.unwrap();
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        };

        let dir = work_dir();
        let task = mgr.spawn_for_foreground(
            cmd.to_string(),
            None,
            "main".into(),
            dir.path(),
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

    #[tokio::test]
    async fn quick_foreground_command_does_not_create_persistent_task() {
        crate::tests::init_test_data_root();
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let db = crate::repo::init_memory_db();
        let session = crate::tests::unique_session_id("quick");
        let mut manager =
            std::sync::Arc::new(BackgroundExecutor::new(session.clone(), registry.clone()));
        std::sync::Arc::get_mut(&mut manager)
            .expect("manager is uniquely owned")
            .set_db(db.clone());
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        };

        let dir = work_dir();
        let task = manager.spawn_for_foreground(
            cmd.to_string(),
            Some("快速命令".to_string()),
            "main".to_string(),
            dir.path(),
            tokio_util::sync::CancellationToken::new(),
        );
        let output_path = output_path_for(&session, "main", &task.task_id);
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
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let db = crate::repo::init_memory_db();
        let session = crate::tests::unique_session_id("promote");
        let mut manager =
            std::sync::Arc::new(BackgroundExecutor::new(session.clone(), registry.clone()));
        std::sync::Arc::get_mut(&mut manager)
            .expect("manager is uniquely owned")
            .set_db(db.clone());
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
            tokio_util::sync::CancellationToken::new(),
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
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let session = crate::tests::unique_session_id("stream");
        let mgr = BackgroundExecutor::new(session.clone(), registry.clone());
        let cmd = if cfg!(target_os = "windows") {
            "Write-Output early; Start-Sleep -Seconds 30"
        } else {
            "echo early; sleep 30"
        };
        let token = tokio_util::sync::CancellationToken::new();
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

    /// 落定以进程退出为准：命令自己退了，它派生的孙进程还攥着 stdout 写端
    /// （EOF 要等孙进程退才到），任务也不该挂在 Running 上等管道。
    ///
    /// 判定靠顺序而不是计时：完成通知到达时输出里还没有截断说明（说明排空
    /// 尚未发生），随后那条说明才出现（排空在落定之后进行、到点收工），
    /// 而落定前已写盘的输出始终读得到
    #[tokio::test]
    async fn settle_follows_process_exit_even_when_grandchild_holds_the_pipe() {
        crate::tests::init_test_data_root();
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let session = crate::tests::unique_session_id("pipe");
        let mgr = BackgroundExecutor::new(session.clone(), registry.clone());
        let mut rx = registry.take_receiver().await.unwrap();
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
            tokio_util::sync::CancellationToken::new(),
            None,
        );

        // 上限只用来防挂（Windows 上解释器启动本身要一两秒），不排时序
        let done = tokio::time::timeout(std::time::Duration::from_secs(60), rx.recv())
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
                Some(TaskStatus::Done { .. })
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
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
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let _ = tokio::fs::remove_file(&path).await;
    }

    /// 关闭之后再 spawn 必须被拒：shutdown 取走 tracker 之后，
    /// 旧实现会新建一个没人等的 tracker，任务跑在 shutdown 视野之外
    #[tokio::test]
    async fn shutdown_waits_for_tasks_then_refuses_new_ones() {
        let registry = std::sync::Arc::new(TaskRegistry::new_for_test());
        let mgr = BackgroundExecutor::new(crate::tests::unique_session_id("shutdown"), registry);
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
