//! TaskRegistry — 按会话组织的实体登记表 + 出生通道 + 统一通知通道
//!
//! 实体生命周期管理的唯一家：工具只声明生什么
//! （spawn），登记、任务令牌、终态防护（CAS）、通知、淘汰全在这里。
//! settle 只在 Running 时生效——任何迟到的写（如被终止进程的退出 watcher）
//! 都覆盖不了先到的终态，竞态从数据层防住，不靠调用方小心。

use std::path::PathBuf;
use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{broadcast, mpsc};

use crate::agent::tools::ToolAppId;

/// 受管对象所属的域。App 对象使用 ToolAppId；子 Agent 是会话域的一等
/// 对象；shell 的后台命令和持久进程是执行域内置形态。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TaskDomain {
    Shell,
    Agent,
    App(ToolAppId),
}

/// 受管对象的开放种类标识：domain 回答归属域，kind 回答对象形态。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskKind {
    domain: TaskDomain,
    kind: Arc<str>,
}

impl TaskKind {
    pub fn new(app_id: ToolAppId, kind: impl Into<Arc<str>>) -> Self {
        Self {
            domain: TaskDomain::App(app_id),
            kind: kind.into(),
        }
    }

    pub fn background_command() -> Self {
        Self {
            domain: TaskDomain::Shell,
            kind: "background-command".into(),
        }
    }

    pub fn process() -> Self {
        Self {
            domain: TaskDomain::Shell,
            kind: "process".into(),
        }
    }

    pub fn sub_agent() -> Self {
        Self {
            domain: TaskDomain::Agent,
            kind: "sub-agent".into(),
        }
    }

    pub fn app_id(&self) -> Option<&ToolAppId> {
        match &self.domain {
            TaskDomain::App(app_id) => Some(app_id),
            TaskDomain::Shell | TaskDomain::Agent => None,
        }
    }

    pub fn name(&self) -> &str {
        &self.kind
    }

    pub fn label(&self) -> String {
        match &self.domain {
            TaskDomain::Shell => format!("shell.{}", self.kind),
            TaskDomain::Agent => format!("agent.{}", self.kind),
            TaskDomain::App(app_id) => format!("{app_id}.{}", self.kind),
        }
    }

    pub fn is_background_command(&self) -> bool {
        *self == Self::background_command()
    }

    pub fn is_process(&self) -> bool {
        *self == Self::process()
    }

    pub fn is_sub_agent(&self) -> bool {
        *self == Self::sub_agent()
    }
}

/// 真正的执行失败原因。命令进程正常运行但以非零码退出仍属于
/// `TaskStatus::Done { exit }`；这里只覆盖无法按“命令已完成”处理的情况。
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

    pub fn reason(&self) -> &str {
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
    /// 子 agent 待机：一轮干完、活着、随时能再派。
    /// 不是终态——task_list 里模型看到 idle 知道这个子 agent 还能用
    Idle,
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
            TaskStatus::Idle => "idle".to_string(),
            TaskStatus::Done { exit: Some(c) } => format!("done (exit {c})"),
            TaskStatus::Done { exit: None } => "done".to_string(),
            TaskStatus::Failed(reason) => reason.label(),
            TaskStatus::Cancelled => "cancelled".to_string(),
        }
    }
    pub fn is_terminal(&self) -> bool {
        !matches!(self, TaskStatus::Running | TaskStatus::Idle)
    }
}

/// 实体的停止入口：创建时由创建者声明「怎么停我」——后台命令取消任务
/// 令牌、进程终止并摘除、子 agent 打断当前轮。task_terminate 统一调它，
/// 不按种类分派（与读输出同一个模式：实体的内部只有创建者知道）
#[async_trait::async_trait]
pub trait TaskStop: Send + Sync {
    /// 请求停止。返回 false = 已结束（幂等空操作）
    async fn stop(&self) -> bool;
}

/// 实体的读输出入口：创建时由创建者声明自己的输出在哪、怎么读
/// （后台命令=落盘文件、进程=内存缓冲快照、子 agent=存档尾部）。
/// task_output 统一调它，不按种类分派——工具域因此不认识任何实体的内部
#[async_trait::async_trait]
pub trait TaskOutputSource: Send + Sync {
    /// 读输出。offset 为 None 从头读；返回读到的文本
    async fn read(&self, offset: Option<usize>) -> String;
}

/// 一条登记行
pub struct TaskRecord {
    pub id: String,
    /// 发起/拥有这个执行单元的 agent；子 agent 任务归主 agent 所有
    pub agent_id: String,
    pub kind: TaskKind,
    /// 展示名字（子 agent 由主 agent 命名；命令 / 进程为空）。task_list 与
    /// task_output / task_terminate 的寻址都接受它（空 = 无名，只认 id）
    pub name: String,
    /// 命令或任务说明
    pub summary: String,
    /// 小进度投影；内部进度对象由创建者保存。
    pub progress: Option<TaskProgress>,
    /// App 私有状态定位；通用层不解释领域状态。
    pub state_ref: Option<String>,
    pub status: TaskStatus,
    /// 读输出入口（创建时声明；None = 该实体没有可读输出）
    pub output: Option<Arc<dyn TaskOutputSource>>,
    /// 停止入口（创建时声明；None = 不可停止）
    pub stop: Option<Arc<dyn TaskStop>>,
    pub started_at: String,
    pub updated_at: String,
}

/// 给控制面和模型看的小进度投影；不承载 App 的完整内部状态。
#[derive(Debug, Clone)]
pub struct TaskProgress {
    pub message: String,
    pub current: Option<u64>,
    pub total: Option<u64>,
}

impl TaskProgress {
    pub fn label(&self) -> String {
        match (self.current, self.total) {
            (Some(current), Some(total)) => format!("{} ({current}/{total})", self.message),
            (Some(current), None) => format!("{} ({current})", self.message),
            _ => self.message.clone(),
        }
    }
}

/// 输出路径定位闭包（task_id → 落盘路径）
pub type OutputPathFor = std::sync::Arc<dyn Fn(&str) -> PathBuf + Send + Sync>;

/// 输出源定位闭包（task_id → 读法；出生后 id 才有，与路径闭包同理）
pub type OutputSourceFor = Arc<dyn Fn(&str) -> Arc<dyn TaskOutputSource> + Send + Sync>;

/// 出生说明：登记行的内容。监视与终态由持 guard 的一方报。
pub struct TaskSpawn {
    /// 发起/拥有这个执行单元的 agent
    pub agent_id: String,
    pub kind: TaskKind,
    /// 展示名字（子 agent 用；命令 / 进程留空）
    pub name: String,
    pub summary: String,
    /// 小进度投影（出生时通常为 None，后续由 guard 更新）
    pub progress: Option<TaskProgress>,
    /// App 私有状态定位；通用层不解释这个引用
    pub state_ref: Option<String>,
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
    registry: Arc<TaskRegistry>,
    session_id: String,
    agent_id: String,
}

impl TaskGuard {
    /// 终态落定。返回 false = 登记行已是终态（迟到的写被 CAS 拒绝）
    pub fn settle(&self, status: TaskStatus) -> bool {
        self.registry.settle(&self.session_id, &self.id, status)
    }

    /// 更新进度投影。只改变控制面可见状态，不通知模型；终态仍走 finish。
    pub fn progress(&self, progress: TaskProgress) -> bool {
        self.registry
            .update_progress(&self.session_id, &self.id, progress)
    }

    /// 落定 + 发完成通知（notice 是给模型的消息体，走注入管线）。
    /// 落定被 CAS 拒绝（已有终态，如用户先终止了）则不发——迟到的完成
    /// 不该产生幽灵通知
    pub fn finish(self, status: TaskStatus, notice: String) {
        if self.settle(status) {
            self.registry.notify(Notice {
                session_id: self.session_id.clone(),
                target_agent_id: Some(self.agent_id.clone()),
                text: notice,
                // 自发型：受唤醒预算管（定时器等约定型不经过这里）
                scheduled: false,
                source: wem_protocol::session::MessageSource::Notice,
            });
        }
    }

    /// 会话 id（落库与通知的归属；spawn 时记下，调用方不用反复传）
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }
}

/// 统一通知（tasks/tools/timer 的生产者 → 注入监听循环）。
/// text 是给模型的消息体；source 是注入消息的来源标记（子 agent 的
/// 汇报保持 SubAgent 分账可见，其余默认 Notice）；scheduled 区分约定型
/// （预算不管）与自发型（预算管）
pub struct Notice {
    pub session_id: String,
    /// 通知目标 agent；None 表示主 agent
    pub target_agent_id: Option<String>,
    pub text: String,
    pub scheduled: bool,
    pub source: wem_protocol::session::MessageSource,
}

/// 复制登记行并替换控制面可变字段。Arc 行可能正被快照共享，因此所有
/// 状态迁移都替换为新行；output / stop / state_ref 继续由创建者声明。
fn replace_record(
    row: &TaskRecord,
    status: TaskStatus,
    progress: Option<TaskProgress>,
    summary: String,
) -> TaskRecord {
    TaskRecord {
        id: row.id.clone(),
        agent_id: row.agent_id.clone(),
        kind: row.kind.clone(),
        name: row.name.clone(),
        summary,
        progress,
        state_ref: row.state_ref.clone(),
        status,
        output: row.output.clone(),
        stop: row.stop.clone(),
        started_at: row.started_at.clone(),
        updated_at: crate::util::now_iso(),
    }
}
/// 统一登记表：session_id → 该会话的全部实体；实体行记录所属 agent。
/// 出生走 spawn（工具侧的唯一入口）；register 仅限框架内部
/// （子 agent 的出生与再次派活在会话域，直接操作）
pub struct TaskRegistry {
    sessions: Arc<DashMap<String, Vec<Arc<TaskRecord>>>>,
    notify_tx: mpsc::UnboundedSender<Notice>,
    receiver: tokio::sync::Mutex<Option<mpsc::UnboundedReceiver<Notice>>>,
    /// 名册变化广播（载荷 session_id）：登记 / 落定 / 淘汰 / 销毁时发。
    /// 消费方（daemon）重算 roster 推给客户端——执行单元条的数据源。
    /// 只管「集合与状态变了」，不携带内容（消费方自己重算）
    change_tx: broadcast::Sender<String>,
}

impl Default for TaskRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskRegistry {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let (change_tx, _) = broadcast::channel(64);
        Self {
            sessions: Arc::new(DashMap::new()),
            notify_tx: tx,
            receiver: tokio::sync::Mutex::new(Some(rx)),
            change_tx,
        }
    }

    /// 订阅名册变化（session_id 粒度；无订阅者时发送静默丢弃）
    pub fn subscribe_changes(&self) -> broadcast::Receiver<String> {
        self.change_tx.subscribe()
    }

    /// 发送名册变化（各变更方法内部调；无订阅者时正常失败即忽略）
    fn announce(&self, session_id: &str) {
        let _ = self.change_tx.send(session_id.to_string());
    }

    /// 一次性交出通知接收端（daemon 启动时 spawn 的注入监听循环拿走）
    pub async fn take_receiver(&self) -> Option<mpsc::UnboundedReceiver<Notice>> {
        self.receiver.lock().await.take()
    }

    /// 出生通道：登记（Running）+ 发任务令牌，返回 guard。
    /// 持 guard 的一方在实体结束时 settle / finish；框架不管监视——
    /// 监视是执行逻辑（进程 wait / 轮次结束 / 到点），各实体不同
    pub fn spawn(self: Arc<Self>, session_id: &str, spec: TaskSpawn) -> TaskGuard {
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.spawn_with_id(session_id, &id, spec)
    }

    /// 指定 id 的出生（进程用 pid、子 agent 用自己的 agent_id——
    /// 登记行 id 与实体的自然句柄一致，task_output/task_terminate 不用翻译）
    pub fn spawn_with_id(
        self: Arc<Self>,
        session_id: &str,
        id: &str,
        spec: TaskSpawn,
    ) -> TaskGuard {
        self.register(
            session_id,
            TaskRecord {
                id: id.to_string(),
                agent_id: spec.agent_id.clone(),
                kind: spec.kind,
                name: spec.name,
                summary: spec.summary,
                progress: spec.progress,
                state_ref: spec.state_ref,
                status: TaskStatus::Running,
                output: spec.output.map(|f| f(id)),
                stop: spec.stop,
                started_at: crate::util::now_iso(),
                updated_at: crate::util::now_iso(),
            },
        );
        TaskGuard {
            id: id.to_string(),
            registry: self,
            session_id: session_id.to_string(),
            agent_id: spec.agent_id,
        }
    }

    /// 名字是否已被本会话的某个任务占用（子 agent 命名唯一性判定用；
    /// 空串不算占用——无名是合法缺省）
    pub fn name_taken(&self, session_id: &str, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        self.sessions
            .get(session_id)
            .map(|t| t.value().iter().any(|r| r.name == name))
            .unwrap_or(false)
    }

    /// 出生登记（同 id 已存在则覆盖——子 agent 再次派活时复用登记行）。
    /// 框架内部入口：子 agent 的出生在会话域；工具侧走 spawn
    pub(crate) fn register(&self, session_id: &str, record: TaskRecord) {
        let id = record.id.clone();
        let mut tasks = self.sessions.entry(session_id.to_string()).or_default();
        tasks.value_mut().retain(|r| r.id != id);
        tasks.value_mut().push(Arc::new(record));
        drop(tasks);
        self.announce(session_id);
    }

    /// 落定（CAS 语义）：登记行仍是 Running 才生效——任何迟到的写
    /// （被终止进程的退出 watcher、取消竞态中的收尾）都覆盖不了先到的终态。
    /// 返回是否生效
    pub fn settle(&self, session_id: &str, task_id: &str, status: TaskStatus) -> bool {
        if let Some(mut tasks) = self.sessions.get_mut(session_id) {
            let v = tasks.value_mut();
            let Some(idx) = v.iter().position(|r| r.id == task_id) else {
                return false;
            };
            if v[idx].status.is_terminal() {
                return false;
            }
            // Arc 行不可原地改（可能共享中），替换为新行；终态清掉进度，
            // 终态说明本身已经足够。
            let row = replace_record(&v[idx], status, None, v[idx].summary.clone());
            v[idx] = Arc::new(row);
            drop(tasks);
            self.announce(session_id);
            return true;
        }
        false
    }

    /// 更新非终态任务的进度投影。进度只驱动界面和后续 task_list，
    /// 不进入通知通道，避免高频进度打断当前执行。
    pub fn update_progress(&self, session_id: &str, task_id: &str, progress: TaskProgress) -> bool {
        let Some(mut tasks) = self.sessions.get_mut(session_id) else {
            return false;
        };
        let v = tasks.value_mut();
        let Some(idx) = v.iter().position(|r| r.id == task_id) else {
            return false;
        };
        if v[idx].status.is_terminal() {
            return false;
        }
        let summary = v[idx].summary.clone();
        let status = v[idx].status.clone();
        let row = replace_record(&v[idx], status, Some(progress), summary);
        v[idx] = Arc::new(row);
        drop(tasks);
        self.announce(session_id);
        true
    }

    /// 发通知（注入监听循环消费 → 注入/唤醒所属会话）。
    /// 完成通知必须保序到达；接收端已关闭时登记表仍保留最终状态。
    pub fn notify(&self, notice: Notice) {
        let _ = self.notify_tx.send(notice);
    }

    /// 子 agent 再派活：非终态行回到 Running 并换说明（输出源不变）。
    /// 终态行（已 Cancelled）返回 false——死了的实体不能复活，要新造
    pub fn rearm(&self, session_id: &str, task_id: &str, summary: String) -> bool {
        if let Some(mut tasks) = self.sessions.get_mut(session_id) {
            let v = tasks.value_mut();
            let Some(idx) = v.iter().position(|r| r.id == task_id) else {
                return false;
            };
            if v[idx].status.is_terminal() {
                return false;
            }
            let row = replace_record(&v[idx], TaskStatus::Running, None, summary);
            v[idx] = Arc::new(row);
            drop(tasks);
            self.announce(session_id);
            return true;
        }
        false
    }

    /// 查单条：id 命中优先，其次按名字（子 agent 命名后 model 可凭名字寻址）。
    /// 空 needle 不按名字匹配——无名任务只认 id
    pub fn find(&self, session_id: &str, needle: &str) -> Option<Arc<TaskRecord>> {
        // 读锁守卫在本函数作用域内绑定——闭包式 or_else 会把守卫提前 drop
        let tasks = self.sessions.get(session_id)?;
        let rows = tasks.value();
        if let Some(r) = rows.iter().find(|r| r.id == needle) {
            return Some(r.clone());
        }
        if needle.is_empty() {
            return None;
        }
        rows.iter().find(|r| r.name == needle).cloned()
    }

    /// 只查某个 agent 拥有的执行单元。
    pub fn find_for_agent(
        &self,
        session_id: &str,
        agent_id: &str,
        needle: &str,
    ) -> Option<Arc<TaskRecord>> {
        self.find(session_id, needle)
            .filter(|task| task.agent_id == agent_id)
    }

    /// 本会话的任务清单（running 在前，其余按启动时间倒序；Arc 共享）
    pub fn list(&self, session_id: &str) -> Vec<Arc<TaskRecord>> {
        let mut all: Vec<Arc<TaskRecord>> = self
            .sessions
            .get(session_id)
            .map(|t| t.value().clone())
            .unwrap_or_default();
        all.sort_by(|a, b| {
            let running = |r: &TaskRecord| matches!(r.status, TaskStatus::Running);
            running(b)
                .cmp(&running(a))
                .then_with(|| b.started_at.cmp(&a.started_at))
        });
        all
    }

    /// 当前仍有生命周期的任务。终态行留在登记表里供 `task_output` 和审计，
    /// 但 roster / `task_list` 不再把它们当作正在运行的对象。
    pub fn list_active(&self, session_id: &str) -> Vec<Arc<TaskRecord>> {
        self.list(session_id)
            .into_iter()
            .filter(|task| !task.status.is_terminal())
            .collect()
    }

    /// 只列某个 agent 拥有的执行单元。
    pub fn list_for_agent(&self, session_id: &str, agent_id: &str) -> Vec<Arc<TaskRecord>> {
        self.list(session_id)
            .into_iter()
            .filter(|task| task.agent_id == agent_id)
            .collect()
    }

    pub fn list_active_for_agent(&self, session_id: &str, agent_id: &str) -> Vec<Arc<TaskRecord>> {
        self.list_active(session_id)
            .into_iter()
            .filter(|task| task.agent_id == agent_id)
            .collect()
    }

    /// 淘汰终态登记行：Running 全保留；终态行按 started_at 保留最近 keep 条。
    /// 返回被淘汰的行（调用方清理关联资源，如后台命令的输出文件）
    pub fn prune(&self, session_id: &str, keep: usize) -> Vec<Arc<TaskRecord>> {
        let Some(mut tasks) = self.sessions.get_mut(session_id) else {
            return Vec::new();
        };
        let mut terminal: Vec<Arc<TaskRecord>> = tasks
            .value()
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
        tasks.value_mut().retain(|r| !remove_ids.contains(&r.id));
        drop(tasks);
        self.announce(session_id);
        removed
    }

    /// 删除单个登记行。只用于“前台等待期内完成、从未成为后台任务”的
    /// 短命令；长任务仍保留终态行供 task_output 和审计使用。
    pub fn remove_task(&self, session_id: &str, task_id: &str) -> Option<Arc<TaskRecord>> {
        let mut tasks = self.sessions.get_mut(session_id)?;
        let idx = tasks.value().iter().position(|r| r.id == task_id)?;
        let removed = Arc::clone(&tasks.value()[idx]);
        tasks.value_mut().remove(idx);
        drop(tasks);
        self.announce(session_id);
        Some(removed)
    }

    /// 会话销毁：登记行全部清掉（daemon 长跑不积死行）
    pub fn remove_session(&self, session_id: &str) {
        self.sessions.remove(session_id);
        self.announce(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, started: &str, running: bool) -> TaskRecord {
        TaskRecord {
            id: id.to_string(),
            agent_id: "main".into(),
            kind: TaskKind::background_command(),
            name: String::new(),
            summary: format!("cmd {id}"),
            progress: None,
            state_ref: None,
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
        let reg = TaskRegistry::new();
        reg.register("s", rec("a", "10:00", false));
        reg.register("s", rec("b", "10:01", true));
        reg.register("other", rec("x", "10:02", true)); // 别的会话不串

        let list = reg.list("s");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "b"); // running 在前

        assert!(reg.settle(
            "s",
            "b",
            TaskStatus::Failed(TaskFailureReason::command("boom"))
        ));
        assert!(matches!(
            reg.find("s", "b").unwrap().status,
            TaskStatus::Failed(_)
        ));
        assert!(reg.find("s", "nope").is_none());
    }

    #[test]
    fn active_projection_hides_terminal_rows_but_keeps_them_addressable() {
        let reg = TaskRegistry::new();
        reg.register("s", rec("running", "10:00", true));
        reg.register("s", rec("finished", "10:01", false));

        assert_eq!(reg.list("s").len(), 2);
        let active = reg.list_active("s");
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "running");
        assert!(
            reg.find("s", "finished").is_some(),
            "终态行仍可 task_output"
        );
    }

    #[test]
    fn task_owner_filters_list_and_find() {
        let reg = TaskRegistry::new();
        reg.register("s", rec("main-task", "10:00", true));
        let mut sub_task = rec("sub-task", "10:01", true);
        sub_task.agent_id = "sub-1".into();
        reg.register("s", sub_task);

        let sub_tasks = reg.list_for_agent("s", "sub-1");
        assert_eq!(sub_tasks.len(), 1);
        assert_eq!(sub_tasks[0].id, "sub-task");
        assert!(reg.find_for_agent("s", "sub-1", "sub-task").is_some());
        assert!(reg.find_for_agent("s", "main", "sub-task").is_none());
    }

    /// CAS：先到的终态不被迟到的写覆盖（被终止进程的退出 watcher 竞态）
    #[test]
    fn settle_is_cas_late_writer_rejected() {
        let reg = TaskRegistry::new();
        reg.register("s", rec("a", "10:00", true));
        // 用户终止先到：Cancelled
        reg.settle("s", "a", TaskStatus::Cancelled);
        // 退出 watcher 迟到：想写 Done——必须被拒
        reg.settle("s", "a", TaskStatus::Done { exit: Some(0) });
        assert!(matches!(
            reg.find("s", "a").unwrap().status,
            TaskStatus::Cancelled
        ));
    }

    /// 出生通道：spawn 发 guard（登记 + 令牌），finish 落定，terminate 幂等
    #[tokio::test]
    async fn spawn_guard_finish_cycle() {
        let reg = Arc::new(TaskRegistry::new());
        let mut rx = reg.take_receiver().await.unwrap();
        let guard = reg.clone().spawn(
            "s1",
            TaskSpawn {
                agent_id: "main".into(),
                kind: TaskKind::background_command(),
                name: String::new(),
                summary: "cargo build".into(),
                progress: None,
                state_ref: None,
                output: None,
                stop: None,
            },
        );
        // 出生即登记
        assert_eq!(reg.list("s1")[0].summary, "cargo build");
        // 通知通道连通
        let guard_id = guard.id.clone();
        guard.finish(TaskStatus::Done { exit: Some(0) }, "build ok".into());
        let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("通知应到达")
            .expect("通道开");
        assert_eq!(got.text, "build ok");
        assert!(!got.scheduled);
        assert!(matches!(
            reg.find("s1", &guard_id).unwrap().status,
            TaskStatus::Done { .. }
        ));
    }

    /// 开放 kind 与进度投影：App 新增长期对象不需要修改 TaskKind 枚举；
    /// 高频进度只更新控制面，不发模型通知。
    #[test]
    fn open_kind_tracks_progress_without_notice() {
        let reg = Arc::new(TaskRegistry::new());
        let guard = reg.clone().spawn(
            "s",
            TaskSpawn {
                agent_id: "main".into(),
                kind: TaskKind::new(crate::agent::tools::ToolAppId::builtin("indexer"), "build"),
                name: String::new(),
                summary: "build code index".into(),
                progress: None,
                state_ref: Some("apps/indexer/objects/index-1".into()),
                output: None,
                stop: None,
            },
        );
        assert!(guard.progress(TaskProgress {
            message: "scanning files".into(),
            current: Some(12),
            total: Some(30),
        }));
        let row = reg.find("s", &guard.id).unwrap();
        assert_eq!(
            row.kind.app_id().map(ToolAppId::as_str),
            Some("builtin:indexer")
        );
        assert_eq!(row.kind.name(), "build");
        assert_eq!(
            row.state_ref.as_deref(),
            Some("apps/indexer/objects/index-1")
        );
        assert_eq!(
            row.progress.as_ref().unwrap().label(),
            "scanning files (12/30)"
        );

        assert!(guard.settle(TaskStatus::Done { exit: None }));
        assert!(reg.find("s", &guard.id).unwrap().progress.is_none());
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
        let reg = Arc::new(TaskRegistry::new());
        reg.clone().spawn(
            "s",
            TaskSpawn {
                agent_id: "main".into(),
                kind: TaskKind::process(),
                name: String::new(),
                summary: "x".into(),
                progress: None,
                state_ref: None,
                output: None,
                stop: Some(Arc::new(Counting(hits.clone()))),
            },
        );
        let row = reg.find("s", &reg.list("s")[0].id).unwrap();
        let stop = row.stop.clone().expect("停止入口应登记");
        assert!(stop.stop().await, "首次停止生效");
        assert!(!stop.stop().await, "重复停止是幂等空操作");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn prune_keeps_running_and_recent_terminal() {
        let reg = TaskRegistry::new();
        reg.register("s", rec("r", "10:00", true)); // running：永不淘汰
        for i in 0..22 {
            reg.register("s", rec(&format!("t{i:02}"), &format!("10:{i:02}"), false));
        }
        let removed = reg.prune("s", 20);
        assert_eq!(removed.len(), 2);
        // 最旧的淘汰，running 和最近终态保留
        assert!(reg.find("s", "t00").is_none());
        assert!(reg.find("s", "t01").is_none());
        assert!(reg.find("s", "t21").is_some());
        assert!(reg.find("s", "r").is_some());
        // 不超上限：原样返回空
        assert!(reg.prune("s", 20).is_empty());
    }

    #[test]
    fn remove_session_drops_all_rows() {
        let reg = TaskRegistry::new();
        reg.register("s", rec("a", "10:00", true));
        reg.register("s", rec("b", "10:01", false));
        reg.remove_session("s");
        assert!(reg.list("s").is_empty());
    }

    /// 寻址：id 命中优先，其次名字（子 agent 命名后可凭名字 task_output /
    /// task_terminate）；空 needle 不按名字匹配
    #[test]
    fn find_resolves_by_id_then_name() {
        let reg = TaskRegistry::new();
        let mut named = rec("sub-1", "10:00", true);
        named.name = "文档审计".into();
        reg.register("s", named);
        reg.register("s", rec("sub-2", "10:01", true));

        assert_eq!(reg.find("s", "sub-1").unwrap().id, "sub-1", "id 命中");
        assert_eq!(reg.find("s", "文档审计").unwrap().id, "sub-1", "名字命中");
        assert!(reg.find("s", "未占用").is_none());
        assert!(reg.find("s", "").is_none(), "空针不匹配无名行");

        assert!(reg.name_taken("s", "文档审计"));
        assert!(!reg.name_taken("s", ""), "空名不算占用");
        assert!(!reg.name_taken("s", "子代理"));
    }

    /// 名册变化广播：登记与落定各发一次（session_id 粒度）。
    /// CAS 拒绝的迟到写没有变化，不发
    #[tokio::test]
    async fn changes_broadcast_on_mutation() {
        let reg = TaskRegistry::new();
        let mut rx = reg.subscribe_changes();
        reg.register("s1", rec("a", "10:00", true));
        assert_eq!(rx.recv().await.unwrap(), "s1");
        assert!(reg.settle("s1", "a", TaskStatus::Done { exit: Some(0) }));
        assert_eq!(rx.recv().await.unwrap(), "s1");
        assert!(!reg.settle("s1", "a", TaskStatus::Cancelled));
        assert!(rx.try_recv().is_err(), "被 CAS 拒绝的写不应发变化");
    }
}
