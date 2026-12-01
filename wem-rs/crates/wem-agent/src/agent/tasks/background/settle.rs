//! 终态落定与持久化 — 五个终态分支在这里汇合
//!
//! 监视任务的五个终态（spawn 失败 / wait 失败 / 正常完成 / 用户终止 /
//! 会话销毁）在 TaskFinalizer::settle 汇合，分支里只留差异：杀进程、终态、
//! 文案。background_tasks 的 status 标签与 outcome_summary 格式只在这个
//! 文件定义，写（label）与读（from_row）共用同一份；行本身的登记
//!（出生 + 落定）也只走这个文件。

use std::sync::Arc;

use tokio::sync::Mutex as AsyncMutex;

use crate::agent::tasks::{TaskFailureReason, TaskGuard, TaskRegistry, TaskStatus};

use super::handoff::ForegroundHandoff;
use super::output::{OutputState, output_path_for};

/// 终态登记行保留条数上限（防无限增长；最旧的先出，输出文件一并清理）
const MAX_TERMINAL_TASKS: usize = 20;

pub(super) struct TaskFinalize<'a> {
    pub(super) guard: TaskGuard,
    pub(super) foreground: Option<&'a Arc<ForegroundHandoff>>,
    pub(super) status: TaskStatus,
    /// 交回前台时作为工具结果的文本
    pub(super) output: String,
    /// 完成通知文案（取消类终态为空 = 不通知）
    pub(super) notice: String,
    pub(super) notify_after_waiter_drops: bool,
}

/// 终态公共收尾的共享上下文：登记表句柄、持久目标与任务身份。监视任务
/// 的五个终态分支（spawn 失败 / wait 失败 / 正常完成 / 用户终止 / 会话销毁）
/// 在 settle 汇合，分支里只留差异
pub(super) struct TaskFinalizer {
    pub(super) registry: Arc<TaskRegistry>,
    /// 持久登记（None = 测试态，内存自足）
    pub(super) db: Option<crate::repo::Db>,
    pub(super) task_id: String,
    pub(super) session_id: String,
    pub(super) owner: String,
    pub(super) summary: String,
    pub(super) started_at: String,
}

impl TaskFinalizer {
    /// 终态公共收尾：试交前台（成 = 任务已了，返回 true，调用方直接
    /// return）→ 否则内存落定 + 通知 → 补持久登记行 → 输出追加尾注并封闭
    ///（epilogue = None：终态判定前已 flush + close）→ 持久行落定 → 淘汰
    /// 超限终态行（prune = false：会话销毁路径不清理，行随库走）
    pub(super) async fn settle(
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
        insert_running(
            &self.db,
            PersistedIdentity {
                id: &self.task_id,
                session_id: &self.session_id,
                owner: &self.owner,
                summary: &self.summary,
                started_at: &self.started_at,
            },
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

// ─── 持久登记的 running 行（出生与落定写同一行）──────────────

/// 一条后台任务在 background_tasks 里的身份列（running 行的五个非状态列）。
///
/// 出生（显式后台 / 前台转后台）与终态补写登记的是同一行：字段按名给出，
/// 免得三个调用处各自把参数排成一行时换错了位置——「摘要」与「开始时刻」
/// 都是自由文本，对调了编译器不会吭声。
pub(super) struct PersistedIdentity<'a> {
    pub(super) id: &'a str,
    pub(super) session_id: &'a str,
    /// 发起任务的 agent（行里的 origin_agent）
    pub(super) owner: &'a str,
    pub(super) summary: &'a str,
    pub(super) started_at: &'a str,
}

/// 登记 running 行（db 为 None = 测试态，内存登记表自足，不落库）
pub(super) fn insert_running(db: &Option<crate::repo::Db>, identity: PersistedIdentity<'_>) {
    let Some(db) = db else {
        return;
    };
    crate::repo::background_repo::insert_running(
        db,
        identity.id,
        identity.session_id,
        identity.owner,
        identity.summary,
        identity.started_at,
    );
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
pub(super) enum PersistedOutcome {
    Done { exit: Option<i32> },
    FailedCommand(String),
    FailedSubAgent(String),
    FailedOutput(String),
    Interrupted(String),
    Cancelled(String),
}

impl PersistedOutcome {
    /// 写侧：内存终态 → 持久形态（Running 不是终态，不落持久层）
    pub(super) fn from_status(status: &TaskStatus) -> Option<Self> {
        match status {
            TaskStatus::Running => None,
            TaskStatus::Done { exit } => Some(Self::Done { exit: *exit }),
            TaskStatus::Failed(reason) => Some(Self::from_failure(reason)),
            TaskStatus::Cancelled => Some(Self::Cancelled("cancelled".into())),
        }
    }

    pub(super) fn from_failure(reason: &TaskFailureReason) -> Self {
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
    pub(super) fn from_row(status: &str, outcome: Option<&str>) -> Self {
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
    pub(super) fn label(&self) -> &'static str {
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
    pub(super) fn summary(&self) -> String {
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
    pub(super) fn to_status(&self) -> TaskStatus {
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
pub(super) fn settle_db(db: &Option<crate::repo::Db>, id: &str, outcome: &PersistedOutcome) {
    if let Some(db) = db {
        crate::repo::background_repo::settle(
            db,
            id,
            outcome.label(),
            &outcome.summary(),
            &crate::time::now_iso(),
        );
    }
}

pub(super) async fn prune_background_tasks(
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

/// 冷装载恢复：持久行 → 内存终态（读写同一张表，见 PersistedOutcome）
pub(super) fn restored_status(
    row: &crate::repo::background_repo::BackgroundTaskRow,
) -> crate::agent::tasks::TaskStatus {
    PersistedOutcome::from_row(&row.status, row.outcome_summary.as_deref()).to_status()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tasks::TaskKind;

    #[tokio::test]
    async fn pruning_removes_memory_db_and_output_together() {
        // 输出文件落在数据根的会话目录下：先指到临时目录，会话 id 本用例独一份
        crate::tests::init_test_data_root();
        let session = crate::tests::unique_session_id("prune");
        let registry = TaskRegistry::new_for_test();
        let db = crate::repo::init_memory_db();
        for i in 0..22 {
            let id = format!("t{i:02}");
            let path = output_path_for(&session, "main", &id);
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
            crate::repo::background_repo::insert_running(&db, &id, &session, "main", &id, "10:00");
            crate::repo::background_repo::settle(&db, &id, "done", "exit 0", "10:01");
        }

        prune_background_tasks(&registry, &Some(db.clone()), &session).await;

        assert_eq!(registry.list().len(), MAX_TERMINAL_TASKS);
        assert_eq!(
            crate::repo::background_repo::list_by_session(&db, &session)
                .unwrap()
                .len(),
            MAX_TERMINAL_TASKS
        );
        for i in 0..2 {
            let path = output_path_for(&session, "main", &format!("t{i:02}"));
            assert!(!tokio::fs::try_exists(path).await.unwrap());
        }
        assert!(
            tokio::fs::try_exists(output_path_for(&session, "main", "t21"))
                .await
                .unwrap()
        );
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
}
