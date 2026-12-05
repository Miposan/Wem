//! Settle — 五种终态的公共收尾与持久事实
//!
//! 监视任务的五个终态分支（起失败 / wait 失败 / 正常完成 / 终止 / 作用域销毁）
//! 在 BackgroundFinalizer::settle 汇合，分支里只留差异。落盘不在内核：
//! 出生 / 落定 / 淘汰三件事作为事实交给 BackgroundLedger，业务决定存哪、存不存

use std::sync::Arc;

use tokio::sync::Mutex as AsyncMutex;

use super::handoff::BackgroundHandoff;
use super::output::BackgroundOutput;
use super::registry::BackgroundRegistry;
use super::task::{BackgroundFailureReason, BackgroundGuard, BackgroundStatus, BackgroundTask};

/// 终态登记行保留条数上限（防无限增长；最旧的先出，输出文件一并清理）
const MAX_TERMINAL_TASKS: usize = 20;

pub struct BackgroundFinalize<'a> {
    pub guard: BackgroundGuard,
    pub handoff: Option<&'a Arc<BackgroundHandoff>>,
    pub status: BackgroundStatus,
    /// 交回前台时作为工具结果的文本
    pub output: String,
    /// 完成通知文案（取消类终态为空 = 不通知）
    pub notice: String,
    pub notify_after_waiter_drops: bool,
}

/// 终态公共收尾的共享上下文：登记表句柄、持久出口与作业身份。监视任务
/// 的五个终态分支在 settle 汇合，分支里只留差异
pub struct BackgroundFinalizer {
    pub registry: Arc<BackgroundRegistry>,
    /// 持久出口（None = 测试态，内存自足）
    pub ledger: Option<Arc<dyn BackgroundLedger>>,
    pub task_id: String,
    pub scope_id: String,
    pub owner: String,
    pub summary: String,
    pub started_at: String,
}

impl BackgroundFinalizer {
    /// 终态公共收尾：试交前台（成 = 作业已了，返回 true，调用方直接
    /// return）→ 否则内存落定 + 通知 → 补持久登记行 → 输出追加尾注并封闭
    ///（epilogue = None：终态判定前已 flush + close）→ 持久行落定 → 淘汰
    /// 超限终态行（prune = false：作用域销毁路径不清理，行随库走）
    pub async fn settle(
        &self,
        output: &Arc<AsyncMutex<BackgroundOutput>>,
        finalize: BackgroundFinalize<'_>,
        epilogue: Option<&str>,
        persisted: Option<PersistedOutcome>,
        prune: bool,
    ) -> bool {
        if self.finish_or_hand_back(finalize) {
            return true;
        }
        insert_running(
            &self.ledger,
            PersistedIdentity {
                id: &self.task_id,
                scope_id: &self.scope_id,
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
            settle_row(&self.ledger, &self.task_id, outcome);
        }
        if prune {
            prune_background_tasks(&self.registry, &self.ledger).await;
        }
        false
    }

    /// 等待者还在时直接回传，避免同一次命令既作为工具结果返回、又作为通知
    /// 注入；等待者已放弃时按后台作业收尾。取消类终态保持原语义：不主动通知
    fn finish_or_hand_back(&self, finalize: BackgroundFinalize<'_>) -> bool {
        let BackgroundFinalize {
            guard,
            handoff,
            status,
            output,
            notice,
            notify_after_waiter_drops,
        } = finalize;
        let handed_back = handoff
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

/// 一条作业在持久登记里的身份列（running 行的五个非状态列）。
///
/// 出生（显式后台 / 前台转后台）与终态补写登记的是同一行：字段按名给出，
/// 免得三个调用处各自把参数排成一行时换错了位置——「摘要」与「开始时刻」
/// 都是自由文本，对调了编译器不会吭声。
pub struct PersistedIdentity<'a> {
    pub id: &'a str,
    pub scope_id: &'a str,
    /// 发起作业的 agent（行里的 origin_agent）
    pub owner: &'a str,
    pub summary: &'a str,
    pub started_at: &'a str,
}

/// 持久登记出口：框架只产出事实，业务决定存哪、存不存。
/// 三件事各一处：出生、落定、淘汰（淘汰连带清理作业自己的输出文件——
/// 文件在哪只有业务知道）
pub trait BackgroundLedger: Send + Sync {
    fn insert_running(&self, identity: PersistedIdentity<'_>);
    fn settle(&self, id: &str, outcome: &PersistedOutcome);
    /// 淘汰的终态行（只剩内存里的最后一份快照；业务按它清文件与库行）
    fn discard(&self, removed: &[Arc<BackgroundTask>]);
}

/// 登记 running 行（ledger 为 None = 测试态，内存登记表自足，不落库）
pub fn insert_running(ledger: &Option<Arc<dyn BackgroundLedger>>, identity: PersistedIdentity<'_>) {
    if let Some(ledger) = ledger {
        ledger.insert_running(identity);
    }
}

// ─── 持久登记的终态（写读同一张表）────────────────────────────

// status 列取值：写（label）与读（from_row）共用这一份，改字面量只改这里
const PERSISTED_DONE: &str = "done";
const PERSISTED_FAILED_COMMAND: &str = "failed-command";
const PERSISTED_FAILED_SUB_AGENT: &str = "failed-subagent";
const PERSISTED_FAILED_OUTPUT: &str = "failed-output";
const PERSISTED_INTERRUPTED: &str = "interrupted";
const PERSISTED_CANCELLED: &str = "cancelled";
const PERSISTED_TIMED_OUT: &str = "timed-out";

/// 持久登记的终态。status 标签与 outcome_summary 的格式只在这里定义：
/// 写侧由内存终态投影（from_status），读侧由行反解（from_row）——两处各自硬编码
/// 字符串时，加一类失败就会有一边忘改，读回来的状态静默降级成 cancelled。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistedOutcome {
    Done { exit: Option<i32> },
    FailedCommand(String),
    FailedSubAgent(String),
    FailedOutput(String),
    Interrupted(String),
    Cancelled(String),
    TimedOut,
}

impl PersistedOutcome {
    /// 写侧：内存终态 → 持久形态（Running 不是终态，不落持久层）
    pub fn from_status(status: &BackgroundStatus) -> Option<Self> {
        match status {
            BackgroundStatus::Running => None,
            BackgroundStatus::Done { exit } => Some(Self::Done { exit: *exit }),
            BackgroundStatus::Failed(reason) => Some(Self::from_failure(reason)),
            BackgroundStatus::Cancelled => Some(Self::Cancelled("cancelled".into())),
            BackgroundStatus::TimedOut => Some(Self::TimedOut),
        }
    }

    pub fn from_failure(reason: &BackgroundFailureReason) -> Self {
        match reason {
            BackgroundFailureReason::CommandFailed { reason } => {
                Self::FailedCommand(reason.clone())
            }
            BackgroundFailureReason::SubAgentFailed { reason } => {
                Self::FailedSubAgent(reason.clone())
            }
            BackgroundFailureReason::OutputPersistenceFailed { reason } => {
                Self::FailedOutput(reason.clone())
            }
            BackgroundFailureReason::DaemonInterrupted { reason } => {
                Self::Interrupted(reason.clone())
            }
        }
    }

    /// 读侧：行 → 持久形态。未知标签按 cancelled 处理但留一条 warn——
    /// 将来新增标签漏改这里时，日志里看得见，不会静默当成功
    pub fn from_row(status: &str, outcome: Option<&str>) -> Self {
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
            PERSISTED_TIMED_OUT => Self::TimedOut,
            _ => {
                if status != PERSISTED_CANCELLED {
                    tracing::warn!(status, "未知的后台任务终态标签，按 cancelled 处理");
                }
                Self::Cancelled(text_or(raw, "cancelled"))
            }
        }
    }

    /// 写侧：status 列
    pub fn label(&self) -> &'static str {
        match self {
            Self::Done { .. } => PERSISTED_DONE,
            Self::FailedCommand(_) => PERSISTED_FAILED_COMMAND,
            Self::FailedSubAgent(_) => PERSISTED_FAILED_SUB_AGENT,
            Self::FailedOutput(_) => PERSISTED_FAILED_OUTPUT,
            Self::Interrupted(_) => PERSISTED_INTERRUPTED,
            Self::Cancelled(_) => PERSISTED_CANCELLED,
            Self::TimedOut => PERSISTED_TIMED_OUT,
        }
    }

    /// 写侧：outcome_summary 列。只有 done 有格式约定（"exit N"，读侧据此还原退出码）
    pub fn summary(&self) -> String {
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
            Self::TimedOut => "deadline exceeded".into(),
        }
    }

    /// 读侧：持久形态 → 内存终态
    pub fn to_status(&self) -> BackgroundStatus {
        match self {
            Self::Done { exit } => BackgroundStatus::Done { exit: *exit },
            Self::FailedCommand(reason) => {
                BackgroundStatus::Failed(BackgroundFailureReason::command(reason.clone()))
            }
            Self::FailedSubAgent(reason) => {
                BackgroundStatus::Failed(BackgroundFailureReason::sub_agent(reason.clone()))
            }
            Self::FailedOutput(reason) => BackgroundStatus::Failed(
                BackgroundFailureReason::output_persistence(reason.clone()),
            ),
            Self::Interrupted(reason) => BackgroundStatus::Failed(
                BackgroundFailureReason::daemon_interrupted(reason.clone()),
            ),
            Self::Cancelled(_) => BackgroundStatus::Cancelled,
            Self::TimedOut => BackgroundStatus::TimedOut,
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

/// 持久行落定（失败可忽略：内存登记表才是状态真源）
pub fn settle_row(
    ledger: &Option<Arc<dyn BackgroundLedger>>,
    id: &str,
    outcome: &PersistedOutcome,
) {
    if let Some(ledger) = ledger {
        ledger.settle(id, outcome);
    }
}

/// 淘汰超限的终态行：先从登记表淘汰，淘汰掉的整份交给持久出口
///（业务清库行与输出文件）
pub async fn prune_background_tasks(
    registry: &BackgroundRegistry,
    ledger: &Option<Arc<dyn BackgroundLedger>>,
) {
    let removed = registry.prune(MAX_TERMINAL_TASKS);
    if removed.is_empty() {
        return;
    }
    if let Some(ledger) = ledger {
        ledger.discard(&removed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 持久状态标签写读同源：每一类终态投影成持久形态再反解，必须还是同一类。
    /// 这条测试盯的是「写侧一份 match、读侧一份 match」的漂移——
    /// 加一类失败却忘了改读侧时，恢复出来的会是 cancelled
    #[test]
    fn persisted_outcome_roundtrips_through_labels() {
        let cases = [
            BackgroundStatus::Done { exit: Some(0) },
            BackgroundStatus::Done { exit: Some(130) },
            BackgroundStatus::Done { exit: None },
            BackgroundStatus::Failed(BackgroundFailureReason::command("spawn failed")),
            BackgroundStatus::Failed(BackgroundFailureReason::sub_agent("agent crashed")),
            BackgroundStatus::Failed(BackgroundFailureReason::output_persistence("disk full")),
            BackgroundStatus::Failed(BackgroundFailureReason::daemon_interrupted("daemon 重启")),
            BackgroundStatus::Cancelled,
            BackgroundStatus::TimedOut,
        ];
        for status in cases {
            let written = PersistedOutcome::from_status(&status).expect("终态应有持久形态");
            let read_back = PersistedOutcome::from_row(written.label(), Some(&written.summary()));
            assert_eq!(read_back, written);
            assert_eq!(read_back.to_status().label(), status.label());
        }
        assert_eq!(
            PersistedOutcome::from_status(&BackgroundStatus::Running),
            None
        );
    }
}
