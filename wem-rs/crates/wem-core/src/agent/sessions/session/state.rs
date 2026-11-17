//! Session 本体：字段与成员行、构造、字段访问器、生命周期门
//!
//! 这个文件回答一个问题：一个会话在内存里长什么样、怎么建、怎么读它的执行
//! 资源、什么时候允许别人再往里塞活（工作租约与关闭门）。其他能力按变化的
//! 理由分在兄弟文件——输入侧 chat、任务侧 notify、对外视图 roster、审批
//! permission、配置 config、对话事实 conversation、子 agent 池 subagents。
//!
//! 私有字段在这里标 pub(super)：兄弟文件同属一个模块、共享同一份不变量，
//! 模块外仍然看不见（对外只有 pub 字段与 pub 方法）。

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{Mutex, RwLock, broadcast};

use wem_protocol::session::main_agent_key;

use crate::agent::runtime::{
    AgentEventStream, AgentRuntime, ExecutionResources, RunHandle, WorkLease,
};
use crate::agent::sessions::MAIN_ACTOR;
use crate::agent::sessions::agent_message_log::AgentMessageLog;
use crate::agent::sessions::session_deps::SessionDeps;

/// 成员登记表的一行。子 agent 池语义：持久执行体，待机 / 运行 / 休眠三态。
/// 真休眠 = runtime 对象销毁（None），状态留在 agents 与消息历史；
/// 唤醒时从流重放重新实例化
pub(crate) struct AgentEntry {
    /// 休眠时为 None（runtime 已销毁，唤醒时从流重放重建）；
    /// 主 agent 恒为 Some（主 agent 不休眠）
    pub runtime: Option<Arc<Mutex<AgentRuntime>>>,
    /// 主 agent 派发时给的展示名字（可用于寻址；空 = 无名，主 agent 恒空）
    pub name: String,
    /// 任务摘要（list_agents / roster 展示）
    pub summary: String,
    /// 成员身份绑定的实时事件流；Runtime 休眠时仍保留
    pub event_tx: AgentEventStream,

    /// 最近活跃时刻（空闲超时休眠判断用）
    pub last_active: std::time::Instant,
    /// 当前 Run 的等待句柄；release/cancel 必须等它退出后才能提交终态。
    pub run: Option<RunHandle>,
    /// 正在执行的关闭动作。存在时拒绝新的投递。
    pub transition: Option<AgentTransition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentTransition {
    Cancel,
    Release,
}

pub struct Session {
    /// 工作租约门：新 Run 持读租约；冷卸载/销毁持写租约。
    lifecycle: Arc<RwLock<()>>,
    active_work: Arc<std::sync::atomic::AtomicUsize>,
    closing: std::sync::atomic::AtomicBool,
    /// 会话 id（与 SessionManager 的 map key 同值）
    pub id: String,
    /// 工作空间归属（None = 全局助手会话，不进项目列表）
    pub workspace: Option<String>,
    /// 会话级生命周期令牌：destroy 时取消，本会话全部 agent（含子 agent）
    /// 的后台维护任务挂它。住这里而非 AgentRuntime——每个 agent 若各自
    /// new 一个，destroy 只取消了主 agent 的，子 agent 的取消不到
    pub session_cancel: tokio_util::sync::CancellationToken,
    /// Session 独占的执行资源：任务、进程、后台任务和文件追踪
    pub(crate) execution: Arc<ExecutionResources>,
    /// 停止本 Session 的任务通知消费循环；卸载或销毁时触发
    pub(super) task_notifications_cancel: tokio_util::sync::CancellationToken,
    /// 主 agent 恒在
    pub(crate) main_agent: AgentEntry,
    /// 子 agent 池
    pub(crate) sub_agents: Arc<DashMap<String, Arc<Mutex<AgentEntry>>>>,
    /// 池级命名与容量约束必须在一个临界区里检查和提交。
    pub(super) sub_pool_lock: Arc<Mutex<()>>,
    /// 事件广播：直接访问，无需锁（subscribe 不该阻塞）
    pub(super) event_tx: AgentEventStream,
    /// Session 元数据变化信号（roster / 队列 / App generation）。
    /// 每个 Session 自己拥有，不经过 daemon 全局广播。
    pub(super) metadata_tx: broadcast::Sender<String>,
    /// 执行上下文：装配时注入的外部资源，之后不再回调 SessionManager
    pub(crate) deps: SessionDeps,
}

pub(crate) struct SessionInit {
    pub id: String,
    pub workspace: Option<String>,
    pub session_cancel: tokio_util::sync::CancellationToken,
    pub main_runtime: Arc<Mutex<AgentRuntime>>,
    pub event_tx: AgentEventStream,
    pub metadata_tx: broadcast::Sender<String>,
    pub execution: Arc<ExecutionResources>,
    pub deps: SessionDeps,
}

impl Session {
    /// 装配（SessionManager 的 create/load 调用；字段一次到位，
    /// 主 agent 随构造入表——Session 建好即含完整成员）
    pub(crate) fn new(init: SessionInit) -> Self {
        let SessionInit {
            id,
            workspace,
            session_cancel,
            main_runtime,
            event_tx,
            metadata_tx,
            execution,
            deps,
        } = init;
        let main_agent = AgentEntry {
            runtime: Some(main_runtime),
            name: String::new(),
            summary: String::new(),
            event_tx: event_tx.clone(),
            last_active: std::time::Instant::now(),
            run: None,
            transition: None,
        };
        Self {
            id,
            workspace,
            session_cancel,
            execution,
            task_notifications_cancel: tokio_util::sync::CancellationToken::new(),
            main_agent,
            sub_agents: Arc::new(DashMap::new()),
            sub_pool_lock: Arc::new(Mutex::new(())),
            event_tx,
            metadata_tx,
            deps,
            lifecycle: Arc::new(RwLock::new(())),
            active_work: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            closing: std::sync::atomic::AtomicBool::new(false),
        }
    }

    // ─── 字段访问器（调用方自己 lock）──────────────

    /// 主 agent 运行时句柄（调用方自己 lock）。主 agent 恒在表里（构造
    /// 插入、无删除路径），expect 只在内存被破坏时触发
    pub fn runtime(&self) -> Arc<Mutex<AgentRuntime>> {
        self.main_agent
            .runtime
            .clone()
            .expect("主 agent 恒有运行时")
    }

    /// 本会话的消息历史。
    pub(crate) fn agent_message_log(&self) -> AgentMessageLog {
        self.deps
            .main_agent_message_log(&main_agent_key(&self.id), &self.id)
    }

    /// 事件通道（订阅本会话主 agent 的实时事件）
    pub fn event_sender(&self) -> AgentEventStream {
        self.event_tx.clone()
    }

    pub async fn agent_stream(&self, agent_id: &str) -> Option<AgentEventStream> {
        if agent_id == MAIN_ACTOR {
            return Some(self.event_tx.clone());
        }
        let entry = self.sub_agents.get(agent_id)?.value().clone();
        Some(entry.lock().await.event_tx.clone())
    }

    // ─── 生命周期门（工作租约 / 关闭）─────────────

    /// 冷卸载前的门检：没有活跃 Run、没有排队输入、没有等待确认、没有运行中的后台任务。
    pub async fn can_unload(&self) -> bool {
        let mut runtimes = vec![self.runtime()];
        let entries: Vec<Arc<Mutex<AgentEntry>>> = self
            .sub_agents
            .iter()
            .map(|entry| entry.value().clone())
            .collect();
        for entry in &entries {
            let entry = entry.lock().await;
            if entry.transition.is_some() {
                return false;
            }
            if let Some(runtime) = &entry.runtime {
                runtimes.push(runtime.clone());
            }
        }
        for runtime in runtimes {
            let rt = runtime.lock().await;
            if rt.is_busy()
                || !rt.pending.is_empty()
                || rt.pending_interaction.is_some()
            {
                return false;
            }
        }
        if self.execution.background.has_active_tasks() {
            return false;
        }
        self.execution
            .tasks
            .list()
            .iter()
            .all(|task| !matches!(task.status, crate::agent::tasks::TaskStatus::Running))
    }

    /// 尝试取得关闭租约。写租约与所有工作读租约互斥，因此一旦返回，
    /// 后续 start/inject/spawn/fork 都无法越过卸载检查。
    pub async fn try_close(&self) -> Option<tokio::sync::OwnedRwLockWriteGuard<()>> {
        if !self.begin_closing() {
            return None;
        }
        let guard = match self.lifecycle.clone().try_write_owned() {
            Ok(guard) => guard,
            Err(_) => {
                self.reopen();
                return None;
            }
        };
        if self.can_unload().await {
            Some(guard)
        } else {
            self.reopen();
            None
        }
    }

    pub(crate) fn begin_closing(&self) -> bool {
        self.closing
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) async fn wait_closed(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.lifecycle.clone().write_owned().await
    }

    pub(crate) fn reopen(&self) {
        self.closing
            .store(false, std::sync::atomic::Ordering::Release);
    }

    pub(super) async fn work_lease(&self) -> Option<WorkLease> {
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        let guard = self.lifecycle.clone().read_owned().await;
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        Some(WorkLease::new(guard, self.active_work.clone()))
    }

    pub(crate) fn has_active_work(&self) -> bool {
        self.active_work.load(std::sync::atomic::Ordering::Acquire) > 0
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task_notifications_cancel.cancel();
    }
}
