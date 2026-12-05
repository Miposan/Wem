//! BackgroundTask — 一个后台作业在登记表里的形状：种类、终态、停止与读输出入口

use std::sync::Arc;

use crate::agent::tool_source::ToolSource;

/// 受管对象所属的域。shell 的后台命令是执行域内置形态，来源对象自带
/// ToolSource。子 Agent 本体不属于这里（会话域管理），没有第三种域。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BackgroundDomain {
    Shell,
    Source(ToolSource),
}

/// 受管对象的开放种类标识：domain 回答归属域，kind 回答对象形态。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BackgroundKind {
    domain: BackgroundDomain,
    kind: Arc<str>,
}

impl BackgroundKind {
    pub fn new(source: ToolSource, kind: impl Into<Arc<str>>) -> Self {
        Self {
            domain: BackgroundDomain::Source(source),
            kind: kind.into(),
        }
    }

    pub fn background_command() -> Self {
        Self {
            domain: BackgroundDomain::Shell,
            kind: "background-command".into(),
        }
    }

    pub fn source(&self) -> Option<&ToolSource> {
        match &self.domain {
            BackgroundDomain::Source(source) => Some(source),
            BackgroundDomain::Shell => None,
        }
    }

    /// 面向界面的名字：shell 任务叫「shell」，来源任务是它的来源 id。
    /// 内部 kind（background-command 之类）是调度细节，不进界面文案
    pub fn display_name(&self) -> String {
        match &self.domain {
            BackgroundDomain::Shell => "shell".to_string(),
            BackgroundDomain::Source(source) => source.to_string(),
        }
    }

    pub fn is_background_command(&self) -> bool {
        *self == Self::background_command()
    }
}

/// 真正的执行失败原因。命令进程正常运行但以非零码退出仍属于
/// BackgroundStatus::Done { exit }；这里只覆盖无法按“命令已完成”处理的情况。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundFailureReason {
    /// 启动或等待命令进程失败，没能得到正常的进程退出结果。
    CommandFailed { reason: String },
    /// Agent 执行返回错误。
    SubAgentFailed { reason: String },
    /// 命令已经结束，但输出无法可靠持久化。
    OutputPersistenceFailed { reason: String },
    /// 旧 daemon 退出后从持久登记恢复：进程已随旧 daemon 消失。
    DaemonInterrupted { reason: String },
}

impl BackgroundFailureReason {
    pub fn command(reason: impl Into<String>) -> Self {
        Self::CommandFailed {
            reason: reason.into(),
        }
    }

    pub fn output_persistence(reason: impl Into<String>) -> Self {
        Self::OutputPersistenceFailed {
            reason: reason.into(),
        }
    }

    pub fn sub_agent(reason: impl Into<String>) -> Self {
        Self::SubAgentFailed {
            reason: reason.into(),
        }
    }

    pub fn daemon_interrupted(reason: impl Into<String>) -> Self {
        Self::DaemonInterrupted {
            reason: reason.into(),
        }
    }

    pub(crate) fn reason(&self) -> &str {
        match self {
            Self::CommandFailed { reason }
            | Self::SubAgentFailed { reason }
            | Self::OutputPersistenceFailed { reason }
            | Self::DaemonInterrupted { reason } => reason,
        }
    }

    fn label(&self) -> String {
        let kind = match self {
            Self::CommandFailed { .. } => "command failed",
            Self::SubAgentFailed { .. } => "sub agent failed",
            Self::OutputPersistenceFailed { .. } => "output persistence failed",
            Self::DaemonInterrupted { .. } => "daemon interrupted",
        };
        format!("failed ({kind}: {})", self.reason())
    }
}

/// 五种状态：Running 与四种终态。终态只由执行器显式宣布（或框架到点标
/// TimedOut），不从输出流推断——孙进程攥着管道时 EOF 永不到来，推断会错
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundStatus {
    Running,
    /// 自然结束（exit 为 None = 被信号杀死或无法取码）
    Done {
        exit: Option<i32>,
    },
    Failed(BackgroundFailureReason),
    Cancelled,
    /// 超过作业声明的 deadline，框架到点标它并调执行器给的停法
    TimedOut,
}

impl BackgroundStatus {
    pub fn label(&self) -> String {
        match self {
            BackgroundStatus::Running => "running".to_string(),
            BackgroundStatus::Done { exit: Some(c) } => format!("done (exit {c})"),
            BackgroundStatus::Done { exit: None } => "done".to_string(),
            BackgroundStatus::Failed(reason) => reason.label(),
            BackgroundStatus::Cancelled => "cancelled".to_string(),
            BackgroundStatus::TimedOut => "timed out".to_string(),
        }
    }
    pub fn is_terminal(&self) -> bool {
        !matches!(self, BackgroundStatus::Running)
    }
}

/// 实体的停止入口：创建时由创建者声明「怎么停我」——后台命令取消任务
/// 令牌。task_terminate 与框架的超时都统一调它，不按种类分派
/// （与读输出同一个模式：实体的内部只有创建者知道）
#[async_trait::async_trait]
pub trait BackgroundStop: Send + Sync {
    /// 请求停止。返回 false = 已结束（幂等空操作）
    async fn stop(&self) -> bool;
}

/// 实体的读输出入口：创建时由创建者声明自己的输出在哪、怎么读
/// （后台命令 = 落盘文件，按 offset 续读）。
/// task_output 统一调它，不按种类分派——工具域因此不认识任何实体的内部
#[async_trait::async_trait]
pub trait BackgroundOutputSource: Send + Sync {
    /// 读输出。offset 为 None 从头读；None 表示当前没有可追加的新输出。
    async fn read(&self, offset: Option<usize>) -> Option<String>;

    /// 最后一次产出的时刻（文件 mtime / 缓冲最后一次追加）。
    /// None = 这个源不报时间。task_output 用它区分「刚启动还没输出」与
    /// 「已经静默十分钟」——两者在文本上完全一样，模型只能靠它判断要不要等
    async fn last_output_at(&self) -> Option<std::time::SystemTime> {
        None
    }
}

/// 登记行
pub struct BackgroundTask {
    pub id: String,
    /// 发起/拥有这个执行单元的 agent（子 agent 起的后台命令记子 agent，
    /// 完成通知回给它）
    pub agent_id: String,
    pub kind: BackgroundKind,
    /// 命令或任务说明
    pub summary: String,
    pub status: BackgroundStatus,
    /// 读输出入口（创建时声明；None = 该实体没有可读输出）
    pub output: Option<Arc<dyn BackgroundOutputSource>>,
    /// 停止入口（创建时声明；None = 不可停止）
    pub stop: Option<Arc<dyn BackgroundStop>>,
    pub started_at: String,
    pub updated_at: String,
}

/// 输出源定位闭包（task_id → 读法；出生后 id 才有，与路径闭包同理）
pub type OutputSourceFor = Arc<dyn Fn(&str) -> Arc<dyn BackgroundOutputSource> + Send + Sync>;

/// 出生说明：登记行的内容。监视与终态由持 guard 的一方报。
pub struct BackgroundSpawn {
    /// 发起/拥有这个执行单元的 agent
    pub agent_id: String,
    pub kind: BackgroundKind,
    pub summary: String,
    /// 读输出入口的定位方式（创建者声明；None = 无可读输出）
    pub output: Option<OutputSourceFor>,
    /// 停止入口（创建者声明；None = 不可停止）。deadline 到点时框架调它
    pub stop: Option<Arc<dyn BackgroundStop>>,
    /// 时限：到点仍 Running 则框架标 TimedOut 并调停止入口（None = 不限）
    pub deadline: Option<std::time::Duration>,
}

/// 出生句柄：终态落定与通知的入口。
/// 持有它的一方负责在实体结束时调 finish / settle；Drop 不做隐式落定
/// （显式优于隐式——忘了落定的实体在表里永远 running，task_list 可见）
pub struct BackgroundGuard {
    /// 任务 id（task_list / task_output / task_terminate 的凭据）
    pub id: String,
    /// 发起者：完成通知回给谁。子 agent 起的后台任务必须通知子 agent——
    /// 通知固定投给主 agent 时，结束等待的子 agent 永远不会被唤醒
    pub(super) agent_id: String,
    pub(super) registry: Arc<super::registry::BackgroundRegistry>,
}

impl BackgroundGuard {
    /// 终态落定。返回 false = 登记行已是终态（迟到的写被 CAS 拒绝）
    pub fn settle(&self, status: BackgroundStatus) -> bool {
        self.registry.settle(&self.id, status)
    }

    /// 落定 + 发完成通知（notice 是给模型的消息体，走注入管线）。
    /// 落定被 CAS 拒绝（已有终态，如用户先终止了）则不发——迟到的完成
    /// 不该产生幽灵通知
    pub fn finish(self, status: BackgroundStatus, notice: String) {
        if self.settle(status) {
            self.registry.notify(BackgroundNotice {
                owner: self.agent_id.clone(),
                task_id: self.id.clone(),
                kind: BackgroundNoticeKind::Finished,
                text: notice,
            });
        }
    }
}

/// 作业的终态 / 进度事实：框架交给业务的通知出口，业务决定投给谁、怎么唤醒
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundNotice {
    /// 发起该作业的 agent（路由依据；主 agent 的任务由业务折成「投主 agent」）
    pub owner: String,
    pub task_id: String,
    pub kind: BackgroundNoticeKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundNoticeKind {
    /// 完成 / 失败 / 取消 / 超时：回给发起者，唤醒
    Finished,
    /// 周期进度：不唤醒，留到下一个本来就要动起来的边界
    Progress,
    /// 静默保底提醒：按进度来源记录，但唤醒
    Attention,
}

/// 复制登记行并替换控制面可变字段。Arc 行可能正被快照共享，因此所有
/// 状态迁移都替换为新行；output / stop 继续由创建者声明。
pub(super) fn replace_record(
    row: &BackgroundTask,
    status: BackgroundStatus,
    summary: String,
) -> BackgroundTask {
    BackgroundTask {
        id: row.id.clone(),
        agent_id: row.agent_id.clone(),
        kind: row.kind.clone(),
        summary,
        status,
        output: row.output.clone(),
        stop: row.stop.clone(),
        started_at: row.started_at.clone(),
        updated_at: crate::agent::time::now_iso(),
    }
}
