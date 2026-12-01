//! TaskRegistry — Session 私有的实体登记表 + 出生通道 + 统一通知通道
//!
//! 实体生命周期管理的唯一家：工具只声明生什么
//! （spawn），登记、任务令牌、终态防护（CAS）、通知、淘汰全在这里。
//! settle 只在 Running 时生效——任何迟到的写（如被终止任务的收尾）
//! 都覆盖不了先到的终态，竞态从数据层防住，不靠调用方小心。
//!
//! 登记对象是执行单元（后台命令、来源的长期对象）。子 Agent 本体是会话域的
//! 对话伙伴，不在这里登记（见 sessions/agent_tools.rs）；子 Agent 起的后台
//! 命令仍登记在这里，完成通知回给发起它的子 Agent。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::agent::inbox::InboundSource;
use wem_provider::ContentBlock;

use crate::agent::ledger::{LedgerMessage, MessageSender};
use crate::agent::source_id::SourceId;

/// 受管对象所属的域。shell 的后台命令是执行域内置形态，来源对象自带
/// SourceId。子 Agent 本体不属于这里（会话域管理），没有第三种域。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TaskDomain {
    Shell,
    Source(SourceId),
}

/// 受管对象的开放种类标识：domain 回答归属域，kind 回答对象形态。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskKind {
    domain: TaskDomain,
    kind: Arc<str>,
}

impl TaskKind {
    pub fn new(source: SourceId, kind: impl Into<Arc<str>>) -> Self {
        Self {
            domain: TaskDomain::Source(source),
            kind: kind.into(),
        }
    }

    pub fn background_command() -> Self {
        Self {
            domain: TaskDomain::Shell,
            kind: "background-command".into(),
        }
    }

    pub fn source(&self) -> Option<&SourceId> {
        match &self.domain {
            TaskDomain::Source(source) => Some(source),
            TaskDomain::Shell => None,
        }
    }

    /// 面向界面的名字：shell 任务叫「shell」，来源任务是它的来源 id。
    /// 内部 kind（background-command 之类）是调度细节，不进界面文案
    pub fn display_name(&self) -> String {
        match &self.domain {
            TaskDomain::Shell => "shell".to_string(),
            TaskDomain::Source(source) => source.to_string(),
        }
    }

    pub fn is_background_command(&self) -> bool {
        *self == Self::background_command()
    }
}

/// 真正的执行失败原因。命令进程正常运行但以非零码退出仍属于
/// TaskStatus::Done { exit }；这里只覆盖无法按“命令已完成”处理的情况。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskFailureReason {
    /// 启动或等待命令进程失败，没能得到正常的进程退出结果。
    CommandFailed { reason: String },
    /// Agent 执行返回错误。
    SubAgentFailed { reason: String },
    /// 命令已经结束，但输出无法可靠持久化。
    OutputPersistenceFailed { reason: String },
    /// 旧 daemon 退出后从持久登记恢复：进程已随旧 daemon 消失。
    DaemonInterrupted { reason: String },
}

impl TaskFailureReason {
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

    fn reason(&self) -> &str {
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

/// 实体状态
#[derive(Debug, Clone)]
pub enum TaskStatus {
    Running,
    /// 自然结束（exit 为 None = 被信号杀死或无法取码）
    Done {
        exit: Option<i32>,
    },
    Failed(TaskFailureReason),
    Cancelled,
}

impl TaskStatus {
    pub fn label(&self) -> String {
        match self {
            TaskStatus::Running => "running".to_string(),
            TaskStatus::Done { exit: Some(c) } => format!("done (exit {c})"),
            TaskStatus::Done { exit: None } => "done".to_string(),
            TaskStatus::Failed(reason) => reason.label(),
            TaskStatus::Cancelled => "cancelled".to_string(),
        }
    }
    pub fn is_terminal(&self) -> bool {
        !matches!(self, TaskStatus::Running)
    }
}

/// 实体的停止入口：创建时由创建者声明「怎么停我」——后台命令取消任务
/// 令牌。task_terminate 统一调它，不按种类分派
/// （与读输出同一个模式：实体的内部只有创建者知道）
#[async_trait::async_trait]
pub trait TaskStop: Send + Sync {
    /// 请求停止。返回 false = 已结束（幂等空操作）
    async fn stop(&self) -> bool;
}

/// 实体的读输出入口：创建时由创建者声明自己的输出在哪、怎么读
/// （后台命令 = 落盘文件，按 offset 续读）。
/// task_output 统一调它，不按种类分派——工具域因此不认识任何实体的内部
#[async_trait::async_trait]
pub trait TaskOutputSource: Send + Sync {
    /// 读输出。offset 为 None 从头读；None 表示当前没有可追加的新输出。
    async fn read(&self, offset: Option<usize>) -> Option<String>;

    /// 最后一次产出的时刻（文件 mtime / 缓冲最后一次追加）。
    /// None = 这个源不报时间。task_output 用它区分「刚启动还没输出」与
    /// 「已经静默十分钟」——两者在文本上完全一样，模型只能靠它判断要不要等
    async fn last_output_at(&self) -> Option<std::time::SystemTime> {
        None
    }
}

/// 一条登记行
pub struct TaskRecord {
    pub id: String,
    /// 发起/拥有这个执行单元的 agent（子 agent 起的后台命令记子 agent，
    /// 完成通知回给它）
    pub agent_id: String,
    pub kind: TaskKind,
    /// 命令或任务说明
    pub summary: String,
    pub status: TaskStatus,
    /// 读输出入口（创建时声明；None = 该实体没有可读输出）
    pub output: Option<Arc<dyn TaskOutputSource>>,
    /// 停止入口（创建时声明；None = 不可停止）
    pub stop: Option<Arc<dyn TaskStop>>,
    pub started_at: String,
    pub updated_at: String,
}

/// 输出源定位闭包（task_id → 读法；出生后 id 才有，与路径闭包同理）
pub type OutputSourceFor = Arc<dyn Fn(&str) -> Arc<dyn TaskOutputSource> + Send + Sync>;

/// 出生说明：登记行的内容。监视与终态由持 guard 的一方报。
pub struct TaskSpawn {
    /// 发起/拥有这个执行单元的 agent
    pub agent_id: String,
    pub kind: TaskKind,
    pub summary: String,
    /// 读输出入口的定位方式（创建者声明；None = 无可读输出）
    pub output: Option<OutputSourceFor>,
    /// 停止入口（创建者声明；None = 不可停止）
    pub stop: Option<Arc<dyn TaskStop>>,
}

/// 出生句柄：终态落定与通知的入口。
/// 持有它的一方负责在实体结束时调 finish / settle；Drop 不做隐式落定
/// （显式优于隐式——忘了落定的实体在表里永远 running，task_list 可见）
pub struct TaskGuard {
    /// 任务 id（task_list / task_output / task_terminate 的凭据）
    pub id: String,
    /// 发起者：完成通知回给谁。子 agent 起的后台任务必须通知子 agent——
    /// 通知固定投给主 agent 时，结束等待的子 agent 永远不会被唤醒
    agent_id: String,
    registry: Arc<TaskRegistry>,
}

impl TaskGuard {
    /// 终态落定。返回 false = 登记行已是终态（迟到的写被 CAS 拒绝）
    pub fn settle(&self, status: TaskStatus) -> bool {
        self.registry.settle(&self.id, status)
    }

    /// 落定 + 发完成通知（notice 是给模型的消息体，走注入管线）。
    /// 落定被 CAS 拒绝（已有终态，如用户先终止了）则不发——迟到的完成
    /// 不该产生幽灵通知
    pub fn finish(self, status: TaskStatus, notice: String) {
        if self.settle(status) {
            self.registry
                .notify(Notice::task(&self.agent_id, &self.id, notice));
        }
    }
}

/// Session 内通知（tasks/tools/timer 的生产者 → Session 通知循环）。
///
/// text 只放正文——模型侧的来源前缀（[task …] / [timer] / [sub agent …]）
/// 由 source.label() 统一生成，生产者不各自拼写；
/// source 决定队列优先级与默认的唤醒行为；静默保底提醒显式覆盖唤醒位。
pub struct Notice {
    /// 通知目标 agent；None 表示主 agent
    pub target_agent_id: Option<String>,
    pub text: String,
    /// 来源：决定模型侧前缀、队列优先级与界面渲染（是否进对话流）
    pub source: crate::agent::inbox::InboundSource,
    /// 空闲时是否启动一轮。通常与 source 一致；静默保底提醒例外——
    /// 它仍是任务进度来源，但必须主动唤醒 agent 才能起到兜底作用。
    wakes: bool,
}

impl Notice {
    /// 用户（或主 agent 代用户）发给某个 agent 的消息
    pub fn user(text: String) -> Self {
        Self {
            target_agent_id: None,
            text,
            source: crate::agent::inbox::InboundSource::User,
            wakes: true,
        }
    }

    /// 任务完成 / 失败：回给发起该任务的 agent（主 agent 记 None）
    pub fn task(owner: &str, task_id: &str, text: String) -> Self {
        Self {
            target_agent_id: (owner != crate::agent::identity::MAIN_AGENT_ID)
                .then(|| owner.to_string()),
            text,
            source: crate::agent::inbox::InboundSource::Task {
                id: task_id.to_string(),
            },
            wakes: true,
        }
    }

    /// 子 agent 交回主 agent 的汇报
    pub fn sub_agent_report(agent_id: &str, name: String, text: String) -> Self {
        Self {
            target_agent_id: Some(crate::agent::identity::MAIN_AGENT_ID.to_string()),
            text,
            source: crate::agent::inbox::InboundSource::SubAgent {
                id: agent_id.to_string(),
                name,
            },
            wakes: true,
        }
    }

    /// 任务周期进度：同样回给发起该任务的 agent（主 agent 记 None）。
    /// 与完成通知的区别只在 source——它不唤醒空闲 agent（见 InboundSource::wakes），
    /// 所以内容会留在队列里，等下一次本来就要动起来时在边界被看到
    pub fn task_progress(owner: &str, task_id: &str, text: String) -> Self {
        Self {
            target_agent_id: (owner != crate::agent::identity::MAIN_AGENT_ID)
                .then(|| owner.to_string()),
            text,
            source: crate::agent::inbox::InboundSource::TaskProgress {
                id: task_id.to_string(),
            },
            wakes: false,
        }
    }

    /// 任务长时间没有进度到达：仍按进度消息记录，但主动唤醒 agent。
    /// 周期进度若也唤醒，会把任务通知变成自激循环；静默保底提醒每次只隔
    /// 30 分钟，目的正是让模型发现“任务还活着但可能卡住了”。
    pub fn task_attention(owner: &str, task_id: &str, text: String) -> Self {
        Self {
            target_agent_id: (owner != crate::agent::identity::MAIN_AGENT_ID)
                .then(|| owner.to_string()),
            text,
            source: crate::agent::inbox::InboundSource::TaskProgress {
                id: task_id.to_string(),
            },
            wakes: true,
        }
    }

    /// 定时唤醒
    pub fn timer(target_agent_id: Option<String>, text: String) -> Self {
        Self {
            target_agent_id,
            text,
            source: crate::agent::inbox::InboundSource::Timer,
            wakes: true,
        }
    }

    /// 系统提示（hook / 错误 / 环境变化）
    pub fn system(target_agent_id: Option<String>, text: String) -> Self {
        Self {
            target_agent_id,
            text,
            source: crate::agent::inbox::InboundSource::System,
            wakes: true,
        }
    }

    pub fn wakes(&self) -> bool {
        self.wakes
    }

    /// 通知 → 注入消息：来源标签打头（label 为空则原文），消息身份
    ///（种类 + 发送者）由来源定。主 agent（inject_and_start）与子 agent
    ///（deliver_to_sub_agent）两条投递路径共用——标签拼写与消息形态只此一份
    pub fn to_message(&self) -> LedgerMessage {
        let label = self.source.label();
        let text = if label.is_empty() {
            self.text.clone()
        } else {
            format!("{label} {}", self.text)
        };
        // 来源 → 消息身份。客户端那份同名映射在 wem-protocol 的
        // InboundSource::message（实时投影用）：两侧各一份，规则一致
        match &self.source {
            InboundSource::User => LedgerMessage::user_blocks(
                MessageSender::agent(crate::agent::identity::MAIN_AGENT_ID),
                vec![ContentBlock::Text { text }],
            ),
            InboundSource::Task { id } => {
                LedgerMessage::notice(MessageSender::new(format!("task:{id}")), text)
            }
            InboundSource::TaskProgress { id } => {
                LedgerMessage::notice(MessageSender::new(format!("task-progress:{id}")), text)
            }
            InboundSource::SubAgent { id, .. } => {
                LedgerMessage::sub_agent(MessageSender::agent(id), text)
            }
            InboundSource::Timer => LedgerMessage::notice(MessageSender::new("timer"), text),
            InboundSource::System => LedgerMessage::notice(MessageSender::new("system"), text),
        }
    }
}

/// 复制登记行并替换控制面可变字段。Arc 行可能正被快照共享，因此所有
/// 状态迁移都替换为新行；output / stop 继续由创建者声明。
fn replace_record(row: &TaskRecord, status: TaskStatus, summary: String) -> TaskRecord {
    TaskRecord {
        id: row.id.clone(),
        agent_id: row.agent_id.clone(),
        kind: row.kind.clone(),
        summary,
        status,
        output: row.output.clone(),
        stop: row.stop.clone(),
        started_at: row.started_at.clone(),
        updated_at: crate::time::now_iso(),
    }
}
/// Session 私有的统一登记表；实体行记录所属 agent。
/// 出生走 spawn（工具侧的唯一入口）；register 仅限框架内部
/// （子 agent 的出生与再次派活在会话域，直接操作）
pub struct TaskRegistry {
    owner_session_id: String,
    tasks: Mutex<Vec<Arc<TaskRecord>>>,
    notify_tx: mpsc::UnboundedSender<Notice>,
    receiver: tokio::sync::Mutex<Option<NoticeReceiver>>,
    /// 已投递、通知循环还没取走的条数。通道自己不暴露队列长度，而卸载门检
    /// 要知道「完成通知排着没人消费」——这笔账由投递端加、接收端减
    undelivered: Arc<AtomicUsize>,
    /// 还没到点的定时提醒（timer 工具设的）。它们不是执行单元——没有输出、不进
    /// 任务清单——但占着「这个会话还有事没发生」：卸载门检要知道它们在
    wakeups: Mutex<TaskTracker>,
    /// 名册变化广播（载荷 session_id）：登记 / 落定 / 淘汰 / 销毁时发。
    /// 消费方（daemon）重算 roster 推给客户端——执行单元条的数据源。
    /// 只管「集合与状态变了」，不携带内容（消费方自己重算）
    change_tx: broadcast::Sender<String>,
}

impl TaskRegistry {
    #[cfg(test)]
    pub fn new_for_test() -> Self {
        let (change_tx, _) = broadcast::channel(64);
        Self::for_session(String::new(), change_tx)
    }

    pub(crate) fn for_session(
        owner_session_id: String,
        change_tx: broadcast::Sender<String>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let undelivered = Arc::new(AtomicUsize::new(0));
        Self {
            owner_session_id,
            tasks: Mutex::new(Vec::new()),
            notify_tx: tx,
            receiver: tokio::sync::Mutex::new(Some(NoticeReceiver {
                receiver: rx,
                undelivered: undelivered.clone(),
            })),
            undelivered,
            wakeups: Mutex::new(TaskTracker::new()),
            change_tx,
        }
    }

    /// 发送名册变化（各变更方法内部调；无订阅者时正常失败即忽略）
    fn announce(&self) {
        let _ = self.change_tx.send(self.owner_session_id.clone());
    }

    /// 一次性交出通知接收端（所属 Session 的通知循环拿走）
    pub async fn take_receiver(&self) -> Option<NoticeReceiver> {
        self.receiver.lock().await.take()
    }

    /// 出生通道：登记（Running）+ 发任务令牌，返回 guard。
    /// 持 guard 的一方在实体结束时 settle / finish；框架不管监视——
    /// 监视是执行逻辑（命令 wait / 轮次结束 / 到点），各实体不同
    pub fn spawn(self: Arc<Self>, spec: TaskSpawn) -> TaskGuard {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let agent_id = spec.agent_id.clone();
        self.register(TaskRecord {
            id: id.clone(),
            agent_id: spec.agent_id,
            kind: spec.kind,
            summary: spec.summary,
            status: TaskStatus::Running,
            // 输出源的定位闭包里要 id，所以先建 id 再登记
            output: spec.output.map(|f| f(&id)),
            stop: spec.stop,
            started_at: crate::time::now_iso(),
            updated_at: crate::time::now_iso(),
        });
        TaskGuard {
            id,
            agent_id,
            registry: self,
        }
    }

    /// 出生登记（同 id 已存在则覆盖：登记行 id 唯一）。
    /// 框架内部入口（重启恢复装填登记行）；工具侧走 spawn
    pub(crate) fn register(&self, record: TaskRecord) {
        let id = record.id.clone();
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        tasks.retain(|r| r.id != id);
        tasks.push(Arc::new(record));
        drop(tasks);
        self.announce();
    }

    /// 落定（CAS 语义）：登记行仍是 Running 才生效——任何迟到的写
    /// （被终止任务的收尾、取消竞态中的写）都覆盖不了先到的终态。
    /// 返回是否生效
    pub fn settle(&self, task_id: &str, status: TaskStatus) -> bool {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = tasks.iter().position(|r| r.id == task_id) else {
            return false;
        };
        if tasks[idx].status.is_terminal() {
            return false;
        }
        let row = replace_record(&tasks[idx], status, tasks[idx].summary.clone());
        tasks[idx] = Arc::new(row);
        drop(tasks);
        self.announce();
        true
    }

    /// 发通知（本 Session 的通知循环消费 → 注入/唤醒主 Agent）。
    /// 完成通知必须保序到达；接收端已关闭时登记表仍保留最终状态。
    pub fn notify(&self, notice: Notice) {
        dispatch(
            &self.notify_tx,
            &self.undelivered,
            &self.owner_session_id,
            notice,
        );
    }

    /// 定时投递：after 之后把 notice 送进通知总线；cancel 先到（会话销毁）就不投。
    /// 到点之前它是这个会话的一笔未了之事，见 has_pending_notices
    pub fn notify_after(&self, after: Duration, notice: Notice, cancel: CancellationToken) {
        let tx = self.notify_tx.clone();
        let undelivered = self.undelivered.clone();
        let owner_session_id = self.owner_session_id.clone();
        self.wakeups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .spawn(async move {
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = tokio::time::sleep(after) => {
                        dispatch(&tx, &undelivered, &owner_session_id, notice);
                    }
                }
            });
    }

    /// 通知总线上还有没送达的东西：投了还没被通知循环取走的，或定时提醒还没到点的。
    /// 都只在内存里——卸载门检据此不放行
    pub fn has_pending_notices(&self) -> bool {
        self.undelivered.load(Ordering::Acquire) > 0
            || !self
                .wakeups
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    /// 查单条：登记行 id 精确匹配，别的写法一律算不存在。
    ///
    /// 句柄只有 id 一种：出生时生成、随完成通知带回、也是 task_output 与
    /// task_terminate 的入参。summary 是给人读的描述，不是身份——拿它当
    /// 第二判据会让寻址随文案漂移；它一旦恰好等于另一条任务的 id，id 判据
    /// 先命中，调用方再核对归属就只得到「任务不存在」
    pub fn find(&self, task_id: &str) -> Option<Arc<TaskRecord>> {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|r| r.id == task_id)
            .cloned()
    }

    /// 只查某个 agent 拥有的执行单元：命中之后还要核对归属。别人的任务与
    /// 不存在的任务对调用方就是同一件事（隔离按 agent 划，不按 id 猜）
    pub fn find_for_agent(&self, agent_id: &str, task_id: &str) -> Option<Arc<TaskRecord>> {
        self.find(task_id).filter(|task| task.agent_id == agent_id)
    }

    /// 仍在运行的行。daemon 退休前用它列「即将被中断的任务」——
    /// 这里只读不改状态：终态由下次启动的孤儿修复落定
    pub fn running(&self) -> Vec<Arc<TaskRecord>> {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|r| !r.status.is_terminal())
            .cloned()
            .collect()
    }

    /// 本会话的任务清单（running 在前，其余按启动时间倒序；Arc 共享）
    pub fn list(&self) -> Vec<Arc<TaskRecord>> {
        let mut all = self.tasks.lock().unwrap_or_else(|e| e.into_inner()).clone();
        all.sort_by(|a, b| {
            let running = |r: &TaskRecord| !r.status.is_terminal();
            running(b)
                .cmp(&running(a))
                .then_with(|| b.started_at.cmp(&a.started_at))
        });
        all
    }

    /// 当前仍有生命周期的任务。终态行留在登记表里供 task_output 和审计，
    /// 但 roster / task_list 不再把它们当作正在运行的对象。
    pub fn list_active(&self) -> Vec<Arc<TaskRecord>> {
        self.list()
            .into_iter()
            .filter(|task| !task.status.is_terminal())
            .collect()
    }

    /// 只列某个 agent 拥有的执行单元。
    pub fn list_for_agent(&self, agent_id: &str) -> Vec<Arc<TaskRecord>> {
        self.list()
            .into_iter()
            .filter(|task| task.agent_id == agent_id)
            .collect()
    }

    pub fn list_active_for_agent(&self, agent_id: &str) -> Vec<Arc<TaskRecord>> {
        self.list_active()
            .into_iter()
            .filter(|task| task.agent_id == agent_id)
            .collect()
    }

    /// 淘汰终态登记行：Running 全保留；终态行按 started_at 保留最近 keep 条。
    /// 返回被淘汰的行（调用方清理关联资源，如后台命令的输出文件）
    pub fn prune(&self, keep: usize) -> Vec<Arc<TaskRecord>> {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let mut terminal: Vec<Arc<TaskRecord>> = tasks
            .iter()
            .filter(|r| r.status.is_terminal())
            .cloned()
            .collect();
        if terminal.len() <= keep {
            return Vec::new();
        }
        terminal.sort_by(|a, b| a.started_at.cmp(&b.started_at));
        let excess = terminal.len() - keep;
        let remove_ids: std::collections::HashSet<String> =
            terminal.iter().take(excess).map(|r| r.id.clone()).collect();
        let removed: Vec<Arc<TaskRecord>> = terminal.into_iter().take(excess).collect();
        tasks.retain(|r| !remove_ids.contains(&r.id));
        drop(tasks);
        self.announce();
        removed
    }

    /// 删除单个登记行。只用于“前台等待期内完成、从未成为后台任务”的
    /// 短命令；长任务仍保留终态行供 task_output 和审计使用。
    pub fn remove_task(&self, task_id: &str) -> Option<Arc<TaskRecord>> {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let idx = tasks.iter().position(|r| r.id == task_id)?;
        let removed = Arc::clone(&tasks[idx]);
        tasks.remove(idx);
        drop(tasks);
        self.announce();
        Some(removed)
    }
}

/// 通知总线的接收端（所属 Session 的通知循环拿着它）。取走一条就销一笔「未送达」
/// 的账——卸载门检据此知道完成通知已经有人接手
pub struct NoticeReceiver {
    receiver: mpsc::UnboundedReceiver<Notice>,
    undelivered: Arc<AtomicUsize>,
}

impl NoticeReceiver {
    pub async fn recv(&mut self) -> Option<Notice> {
        let taken = self.receiver.recv().await;
        self.settle(taken.is_some());
        taken
    }

    pub fn try_recv(&mut self) -> Result<Notice, mpsc::error::TryRecvError> {
        let taken = self.receiver.try_recv();
        self.settle(taken.is_ok());
        taken
    }

    /// 取走一条就销一笔账：总线上「还没人接手」的条数减一
    fn settle(&self, taken: bool) {
        if taken {
            self.undelivered.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// 一条通知入总线。先记账再投递：投递与「有没有人在路上」之间不留一个
/// 「已投出去、账上还没有」的窗口。接收端没了就销账、留痕，不中断
fn dispatch(
    tx: &mpsc::UnboundedSender<Notice>,
    undelivered: &AtomicUsize,
    owner_session_id: &str,
    notice: Notice,
) {
    tracing::debug!(
        session = %owner_session_id,
        source = ?notice.source,
        text = %notice.text,
        "任务通知入总线"
    );
    undelivered.fetch_add(1, Ordering::AcqRel);
    if let Err(error) = tx.send(notice) {
        undelivered.fetch_sub(1, Ordering::AcqRel);
        // 接收端没了 = 这个会话此后收不到任何任务完成通知。静默丢弃会让
        // 模型只能靠轮询发现结果，必须留痕——而且要能看出是哪条任务的
        // 通知（来源标签里带 task id）、为什么丢
        tracing::warn!(
            session = %owner_session_id,
            source = %error.0.source.label(),
            reason = "通知接收端已关闭（会话通知循环已退出）",
            "任务通知未送达，已被丢弃"
        );
    }
}

/// 退休中断说明：把即将被中断的任务列成一条消息。
///
/// 纯函数——措辞与列举只有这一处；会话侧拿到后负责落历史。
/// 返回 None = 没有在跑的任务，不需要交代。
pub fn interruption_notice(
    running: &[Arc<TaskRecord>],
) -> Option<crate::agent::ledger::LedgerMessage> {
    if running.is_empty() {
        return None;
    }
    let lines: Vec<String> = running
        .iter()
        // 每条都带 id：重跑与 task_output 靠它认任务，光有摘要认不出来
        .map(|task| format!("- {}（{}）", task.summary, task.id))
        .collect();
    Some(LedgerMessage::notice(
        MessageSender::new("system"),
        format!(
            "[system] daemon 退休：以下后台任务被中断，不会产生结果（客户端断开后进程退出）。\
             需要时请重新运行：\n{}",
            lines.join("\n")
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, started: &str, running: bool) -> TaskRecord {
        TaskRecord {
            id: id.to_string(),
            agent_id: "main".into(),
            kind: TaskKind::background_command(),
            summary: format!("cmd {id}"),
            status: if running {
                TaskStatus::Running
            } else {
                TaskStatus::Done { exit: Some(0) }
            },
            output: None,
            stop: None,
            started_at: started.to_string(),
            updated_at: started.to_string(),
        }
    }

    #[test]
    fn register_settle_list_order() {
        let reg = TaskRegistry::new_for_test();
        reg.register(rec("a", "10:00", false));
        reg.register(rec("b", "10:01", true));

        let list = reg.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "b"); // running 在前

        assert!(reg.settle("b", TaskStatus::Failed(TaskFailureReason::command("boom"))));
        assert!(matches!(
            reg.find("b").unwrap().status,
            TaskStatus::Failed(_)
        ));
        assert!(reg.find("nope").is_none());
    }

    #[test]
    fn active_projection_hides_terminal_rows_but_keeps_them_addressable() {
        let reg = TaskRegistry::new_for_test();
        reg.register(rec("running", "10:00", true));
        reg.register(rec("finished", "10:01", false));

        assert_eq!(reg.list().len(), 2);
        let active = reg.list_active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "running");
        assert!(reg.find("finished").is_some(), "终态行仍可 task_output");
    }

    #[tokio::test]
    async fn task_owner_filters_list_and_find() {
        let reg = TaskRegistry::new_for_test();
        reg.register(rec("main-task", "10:00", true));
        let mut sub_task = rec("sub-task", "10:01", true);
        sub_task.agent_id = "sub-1".into();
        reg.register(sub_task);

        let sub_tasks = reg.list_for_agent("sub-1");
        assert_eq!(sub_tasks.len(), 1);
        assert_eq!(sub_tasks[0].id, "sub-task");
        assert!(reg.find_for_agent("sub-1", "sub-task").is_some());
        assert!(reg.find_for_agent("main", "sub-task").is_none());
    }

    /// CAS：先到的终态不被迟到的写覆盖（被终止任务的收尾竞态）
    #[test]
    fn settle_is_cas_late_writer_rejected() {
        let reg = TaskRegistry::new_for_test();
        reg.register(rec("a", "10:00", true));
        // 用户终止先到：Cancelled
        reg.settle("a", TaskStatus::Cancelled);
        // 退出 watcher 迟到：想写 Done——必须被拒
        reg.settle("a", TaskStatus::Done { exit: Some(0) });
        assert!(matches!(
            reg.find("a").unwrap().status,
            TaskStatus::Cancelled
        ));
    }

    /// 出生通道：spawn 发 guard（登记 + 令牌），finish 落定，terminate 幂等
    #[tokio::test]
    async fn spawn_guard_finish_cycle() {
        let reg = Arc::new(TaskRegistry::new_for_test());
        let mut rx = reg.take_receiver().await.unwrap();
        let guard = reg.clone().spawn(TaskSpawn {
            agent_id: "main".into(),
            kind: TaskKind::background_command(),
            summary: "cargo build".into(),
            output: None,
            stop: None,
        });
        // 出生即登记
        assert_eq!(reg.list()[0].summary, "cargo build");
        // 通知通道连通
        let guard_id = guard.id.clone();
        guard.finish(TaskStatus::Done { exit: Some(0) }, "build ok".into());
        let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("通知应到达")
            .expect("通道开");
        assert_eq!(got.text, "build ok");
        assert!(matches!(
            got.source,
            crate::agent::inbox::InboundSource::Task { id } if id == guard_id
        ));
        assert!(matches!(
            reg.find(&guard_id).unwrap().status,
            TaskStatus::Done { .. }
        ));
    }

    /// 退休中断说明：指明是哪个任务、并说明为什么没有结果
    #[test]
    fn interruption_notice_lists_tasks_and_reason() {
        let reg = Arc::new(TaskRegistry::new_for_test());
        let _guard = reg.clone().spawn(TaskSpawn {
            agent_id: "main".into(),
            kind: TaskKind::background_command(),
            summary: "cargo test".into(),
            output: None,
            stop: None,
        });
        let running = reg.running();
        let message = interruption_notice(&running).expect("有任务就该有说明");
        let text = message.text_content().unwrap_or_default();
        assert!(text.contains("被中断"), "{text}");
        assert!(text.contains("cargo test"), "说明要指明是哪个任务: {text}");
        assert!(interruption_notice(&[]).is_none(), "没有任务时不需要交代");
    }

    /// 开放 kind：来源新增长期对象不需要修改 TaskKind 枚举
    #[test]
    fn open_kind_is_tracked_on_record() {
        let reg = Arc::new(TaskRegistry::new_for_test());
        let kind = TaskKind::new(
            crate::agent::source_id::SourceId::builtin("indexer"),
            "build",
        );
        let guard = reg.clone().spawn(TaskSpawn {
            agent_id: "main".into(),
            kind: kind.clone(),
            summary: "build code index".into(),
            output: None,
            stop: None,
        });
        let row = reg.find(&guard.id).unwrap();
        assert_eq!(
            row.kind.source().map(SourceId::as_str),
            Some("builtin:indexer")
        );
        assert_eq!(row.kind, kind);
    }
    /// 停止入口：创建时声明，tool 统一调用（这里验证约定：stop 一次返回
    /// true，实体自报已停则 false——由创建者的实现保证幂等）
    #[tokio::test]
    async fn stop_hook_is_invoked() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counting(Arc<AtomicUsize>);
        #[async_trait::async_trait]
        impl TaskStop for Counting {
            async fn stop(&self) -> bool {
                self.0.fetch_add(1, Ordering::SeqCst) == 0
            }
        }
        let hits = Arc::new(AtomicUsize::new(0));
        let reg = Arc::new(TaskRegistry::new_for_test());
        reg.clone().spawn(TaskSpawn {
            agent_id: "main".into(),
            kind: TaskKind::background_command(),
            summary: "x".into(),
            output: None,
            stop: Some(Arc::new(Counting(hits.clone()))),
        });
        let row = reg.find(&reg.list()[0].id).unwrap();
        let stop = row.stop.clone().expect("停止入口应登记");
        assert!(stop.stop().await, "首次停止生效");
        assert!(!stop.stop().await, "重复停止是幂等空操作");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn prune_keeps_running_and_recent_terminal() {
        let reg = TaskRegistry::new_for_test();
        reg.register(rec("r", "10:00", true)); // running：永不淘汰
        for i in 0..22 {
            reg.register(rec(&format!("t{i:02}"), &format!("10:{i:02}"), false));
        }
        let removed = reg.prune(20);
        assert_eq!(removed.len(), 2);
        // 最旧的淘汰，running 和最近终态保留
        assert!(reg.find("t00").is_none());
        assert!(reg.find("t01").is_none());
        assert!(reg.find("t21").is_some());
        assert!(reg.find("r").is_some());
        // 不超上限：原样返回空
        assert!(reg.prune(20).is_empty());
    }

    /// 寻址只有 id 一条判据：摘要文字（曾经的「名字」）不是句柄
    #[test]
    fn find_matches_id_only() {
        let reg = TaskRegistry::new_for_test();
        reg.register(rec("sub-1", "10:00", true));
        reg.register(rec("sub-2", "10:01", true));

        assert_eq!(reg.find("sub-1").unwrap().id, "sub-1");
        assert!(reg.find("cmd sub-1").is_none(), "摘要不是句柄");
        assert!(reg.find("").is_none());
    }

    /// 名册变化广播：登记与落定各发一次。
    /// CAS 拒绝的迟到写没有变化，不发
    #[tokio::test]
    async fn changes_broadcast_on_mutation() {
        let (change_tx, mut rx) = broadcast::channel(4);
        let reg = TaskRegistry::for_session("s".into(), change_tx);
        reg.register(rec("a", "10:00", true));
        assert_eq!(rx.recv().await.unwrap(), "s");
        assert!(reg.settle("a", TaskStatus::Done { exit: Some(0) }));
        assert_eq!(rx.recv().await.unwrap(), "s");
        assert!(!reg.settle("a", TaskStatus::Cancelled));
        assert!(rx.try_recv().is_err(), "被 CAS 拒绝的写不应发变化");
    }
    /// 完成通知回给任务的发起者：子 agent 起的后台任务必须通知子 agent。
    /// 固定投主 agent 时，结束等待的子 agent 永远不会被唤醒（它的结果丢失）
    #[tokio::test]
    async fn finish_notifies_the_owner_agent() {
        let reg = Arc::new(TaskRegistry::new_for_test());
        let mut rx = reg.take_receiver().await.unwrap();

        let sub_guard = reg.clone().spawn(TaskSpawn {
            agent_id: "sub-1".into(),
            kind: TaskKind::background_command(),
            summary: "cargo test".into(),
            output: None,
            stop: None,
        });
        sub_guard.finish(TaskStatus::Done { exit: Some(0) }, "done".into());
        let notice = rx.recv().await.expect("子 agent 应收到通知");
        assert_eq!(
            notice.target_agent_id.as_deref(),
            Some("sub-1"),
            "通知应回给发起它的子 agent"
        );

        let main_guard = reg.clone().spawn(TaskSpawn {
            agent_id: "main".into(),
            kind: TaskKind::background_command(),
            summary: "cargo build".into(),
            output: None,
            stop: None,
        });
        main_guard.finish(TaskStatus::Done { exit: Some(0) }, "done".into());
        let notice = rx.recv().await.expect("主 agent 应收到通知");
        assert_eq!(notice.target_agent_id, None, "主 agent 的任务用 None 路由");
    }

    /// 定时提醒到点之前是这个会话的未了之事：总线上看得到它；到点投递，
    /// 会话销毁（cancel）则不投。卸载门检靠它才知道「还有提醒没到点」
    #[tokio::test]
    async fn scheduled_wakeup_is_pending_until_it_fires_or_is_cancelled() {
        let reg = TaskRegistry::new_for_test();
        let mut rx = reg.take_receiver().await.unwrap();
        assert!(!reg.has_pending_notices(), "空总线没有未送达的东西");

        reg.notify_after(
            Duration::from_millis(20),
            Notice::timer(None, "回来看构建".into()),
            CancellationToken::new(),
        );
        assert!(reg.has_pending_notices(), "没到点的提醒算未送达");

        let fired = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("到点应投递")
            .expect("通道开");
        assert_eq!(fired.text, "回来看构建");
        tokio::time::timeout(Duration::from_secs(2), async {
            while reg.has_pending_notices() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("投递完任务退出，总线回到空闲");

        let cancel = CancellationToken::new();
        reg.notify_after(
            Duration::from_secs(3600),
            Notice::timer(None, "不会到点".into()),
            cancel.clone(),
        );
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), async {
            while reg.has_pending_notices() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("会话销毁：提醒随之撤销");
        assert!(rx.try_recv().is_err(), "被撤销的提醒不投递");
    }

    /// 任务视图按 agent 隔离：task_list / task_output / task_terminate 只看得到
    /// 自己名下的。主 agent 不该看到子 agent 的后台命令，反之亦然。
    /// 方案 A（严格隔离）的守卫测试
    #[test]
    fn task_visibility_is_isolated_by_agent() {
        let reg = Arc::new(TaskRegistry::new_for_test());
        let main_guard = reg.clone().spawn(TaskSpawn {
            agent_id: "main".into(),
            kind: TaskKind::background_command(),
            summary: "cargo build".into(),
            output: None,
            stop: None,
        });
        let sub_guard = reg.clone().spawn(TaskSpawn {
            agent_id: "sub-worker".into(),
            kind: TaskKind::background_command(),
            summary: "cargo test".into(),
            output: None,
            stop: None,
        });

        // 各自看得到自己的
        let main_view = reg.list_active_for_agent("main");
        assert_eq!(main_view.len(), 1);
        assert_eq!(main_view[0].summary, "cargo build");
        let sub_view = reg.list_active_for_agent("sub-worker");
        assert_eq!(sub_view.len(), 1);
        assert_eq!(sub_view[0].summary, "cargo test");

        // 第三方看不到任何
        assert!(reg.list_active_for_agent("other").is_empty());

        // task_output 按 id 找也只找得到自己的
        assert!(
            reg.find_for_agent("main", &sub_guard.id).is_none(),
            "主 agent 不该找到子 agent 的任务"
        );
        assert!(
            reg.find_for_agent("sub-worker", &main_guard.id).is_none(),
            "子 agent 不该找到主 agent 的任务"
        );
        assert!(reg.find_for_agent("main", &main_guard.id).is_some());
    }
}
