//! Session — 会话（运行期对象）：一个会话在内存里的自足代表
//!
//! 会话边界模型：会话是一段对话的归属边界，名下成员——一个主 agent（id 恒为 "main"）+
//! 若干子 agent——平铺在成员登记表里。组织归会话：查全景、找审批挂起者、
//! 空闲扫描、销毁取消，全部直接读写成员表，不经过主 agent。
//! AgentRuntime 是纯执行实体（见 runtime/agent.rs），不管组织。
//!
//! 本文件是 Session 概念的全部：定义 + AgentEntry（成员表的行）+ 按分栏
//! 组织的基础、执行与查询方法；子 agent 池实现在 session/subagents.rs。
//! 对外接口的数据形状（错误类型等）在 types.rs；数据侧在 agent_messages /
//! agents 和 sessions 表；集合与生命周期在 manager.rs。

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{Mutex, RwLock, broadcast};

use wem_protocol::context::{
    ContextEntry as SnapshotEntry, ContextEntryStats, ContextRuntime, ContextSnapshot,
    ContextTokenUsage, ContextToolDefinition, ContextToolSet,
};
use wem_protocol::event::{AgentEvent, AgentMembershipState, AgentRunState};
use wem_protocol::message::{Message, MessageKind, MessageSender};
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::{
    AgentConfig, AgentHistoryEntry, AgentHistoryPage, AgentKind, AgentSnapshot, AgentUsageSnapshot,
    PendingApprovalSnapshot, PendingQuestionSnapshot, QueuedInput, RewindPoint, RewindPointKind,
    SessionSnapshot, TaskOutputResult, UserContext, main_agent_key,
};

use crate::agent::context::effective_context_budget;
use crate::agent::runtime::PendingInteraction;
use crate::agent::runtime::loop_runner::{InputPersistFn, PersistFn};
use crate::agent::runtime::{
    AgentEventStream, AgentRuntime, Delivery, ExecutionResources, RunHandle, WorkLease,
};
use crate::agent::tasks::Notice;
use crate::agent::tools::ToolRole;

use super::history::HistoryWrite;
use super::input_commands::{InputCommand, MAIN_ACTOR};
use super::session_deps::SessionDeps;
use super::types::{
    ResolvePermissionError, ResolveQuestionError, SnapshotError, StartChatError, UpdateContextError,
};
use super::{RosterEntry, SessionRoster};

mod subagents;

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

/// 成员快照行：从成员表 clone 出来（id / 摘要 / runtime 句柄），
/// 读锁随收集结束释放——后续 await 不再占成员表的锁
struct MemberSnapshot {
    id: String,
    name: String,
    summary: String,
    runtime: Option<Arc<Mutex<AgentRuntime>>>,
    transition: Option<AgentTransition>,
}

pub struct Session {
    /// 连续唤醒预算（02 阶段七）：空闲会话被任务完成通知唤醒的连续次数
    /// 上限，防「唤醒→起任务→完成→再唤醒」的自激循环。用户输入时重置
    wake_budget: std::sync::atomic::AtomicUsize,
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
    task_notifications_cancel: tokio_util::sync::CancellationToken,
    /// 主 agent 恒在
    pub(crate) main_agent: AgentEntry,
    /// 子 agent 池
    pub(crate) sub_agents: Arc<DashMap<String, Arc<Mutex<AgentEntry>>>>,
    /// 池级命名与容量约束必须在一个临界区里检查和提交。
    sub_pool_lock: Arc<Mutex<()>>,
    /// 事件广播：直接访问，无需锁（subscribe 不该阻塞）
    event_tx: AgentEventStream,
    /// Session 元数据变化信号（roster / 队列 / App generation）。
    /// 每个 Session 自己拥有，不经过 daemon 全局广播。
    metadata_tx: broadcast::Sender<String>,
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

/// 连续唤醒预算默认值（用户输入时重置——用户重新参与就是新一轮对话）
const WAKE_BUDGET_DEFAULT: usize = 3;

/// 手动占用运行态时的兜底复位。正常路径会先同步复位再 disarm；
/// 只有「future 被取消 / 压缩内 panic」这类走不到末尾的情形才由 Drop 兜底，
/// 避免会话永久停在 Running（之后用户消息只会静默入队、没人起轮）
struct RunPlaceholder {
    runtime: Arc<Mutex<AgentRuntime>>,
    armed: bool,
}

impl RunPlaceholder {
    fn new(runtime: Arc<Mutex<AgentRuntime>>) -> Self {
        Self {
            runtime,
            armed: true,
        }
    }

    /// 正常路径已自行复位：撤销兜底，避免重复写状态
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for RunPlaceholder {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let runtime = self.runtime.clone();
        // Drop 里不能 await：交给后台任务复位，保证取消路径也生效
        tokio::spawn(async move {
            runtime.lock().await.set_state(AgentRunState::Idle);
        });
    }
}


impl Session {
    // ─── 构造与基础 ──────────────────────────────────────────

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
            wake_budget: std::sync::atomic::AtomicUsize::new(WAKE_BUDGET_DEFAULT),
            lifecycle: Arc::new(RwLock::new(())),
            active_work: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            closing: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 通知泵：消费本会话任务总线，把每条通知投递给所属 agent。
    ///
    /// 结构分两层：外层循环的唯一职责是「活着」——只有取消、总线关闭、
    /// Session 释放才退出（各留一条 warn）；单条通知的投递失败或 panic
    /// 都只影响那一条（deliver_one_notice 内部消化）。此前没有这层边界：
    /// 一次投递 panic 会无声杀死整个泵，之后所有完成通知都在总线上被
    /// 丢弃——实拍症状是反复出现「任务通知无接收端」而退出日志一条没有
    pub(crate) fn start_task_notifications(self: &Arc<Self>) {
        let tasks = self.execution.tasks.clone();
        let cancel = self.task_notifications_cancel.clone();
        let session = Arc::downgrade(self);
        tokio::spawn(async move {
            let Some(mut notices) = tasks.take_receiver().await else {
                tracing::warn!("通知接收端已被取走：本会话将收不到任务完成通知");
                return;
            };
            loop {
                let notice = tokio::select! {
                    _ = cancel.cancelled() => {
                        tracing::warn!("任务通知循环被取消：本会话不再消费通知");
                        break;
                    }
                    notice = notices.recv() => match notice {
                        Some(notice) => notice,
                        None => {
                            tracing::warn!("任务通知总线关闭：本会话不再消费通知");
                            break;
                        }
                    },
                };
                let Some(session) = session.upgrade() else {
                    tracing::warn!("任务通知循环退出：Session 已释放");
                    break;
                };
                session.deliver_one_notice(notice).await;
            }
        });
    }

    /// 一条通知的完整投递（泵的循环体）：路由 + 注入。
    ///
    /// 显示路径只有一条：泵内每条通知都会注入某个 agent 的队列
    ///（inject_notice → deliver），客户端经 InputQueued（排队区）/
    /// InputClaimed → 消息投影（对话流）看到它——此处再广播 SystemNotice
    /// 就是同一事实两条显示路（ℹ 一条、投影一条，子 agent 汇报曾双显），
    /// 且广播恒发主 agent 流、与注入目标脱钩。SystemNotice 只保留给不进
    /// 任何队列的纯广播（loop_runner 的容灾切换/压缩停滞警告、回退回执）。
    ///
    /// panic 隔离与工具执行（tool_executor）同一套纪律：投递路径上任何
    /// 一处炸掉都转成带原因的 ERROR 后返回，泵继续消费下一条——
    /// 这也让下一次 panic 第一次变得可诊断
    async fn deliver_one_notice(self: &Arc<Self>, notice: Notice) {
        match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
            self.inject_notice(notice),
        ))
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(session = %self.id, %error, "任务通知投递失败");
            }
            Err(payload) => {
                let reason = crate::agent::runtime::loop_runner::panic_message(&payload);
                tracing::error!(
                    session = %self.id,
                    %reason,
                    "任务通知注入 panic：已隔离，泵继续运行"
                );
            }
        }
    }

    pub(crate) fn stop_task_notifications(&self) {
        self.task_notifications_cancel.cancel();
    }

    /// App 目录变化进入本 Session 的元数据通道；Session 移出内存后任务退出。
    pub(crate) fn watch_app_changes(self: &Arc<Self>) {
        let mut changes = self.deps.tools.subscribe_changes();
        let session = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                match changes.recv().await {
                    Ok(_) => {
                        let Some(session) = session.upgrade() else {
                            break;
                        };
                        session.signal_metadata();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    /// 主 agent 运行时句柄（调用方自己 lock）。主 agent 恒在表里（构造
    /// 插入、无删除路径），expect 只在内存被破坏时触发
    pub fn runtime(&self) -> Arc<Mutex<AgentRuntime>> {
        self.main_agent
            .runtime
            .clone()
            .expect("主 agent 恒有运行时")
    }

    /// 本会话的消息历史。
    pub(crate) fn agent_message_log(&self) -> super::agent_message_log::AgentMessageLog {
        self.deps
            .main_agent_message_log(&main_agent_key(&self.id), &self.id)
    }

    /// 子 agent 登记表句柄（watchers / control 持有并发读写用）
    pub(crate) fn sub_agents_map(&self) -> Arc<DashMap<String, Arc<Mutex<AgentEntry>>>> {
        self.sub_agents.clone()
    }

    /// 子 agent 数量（池上限判断用）。表里除主 agent 外全是子 agent
    pub(crate) fn sub_count(&self) -> usize {
        self.sub_agents.len()
    }

    /// 子成员快照（锁外读取的第一步）：主 agent 之外全部成员的
    /// id / 摘要 / runtime 句柄——收集完读锁即释放
    async fn sub_snapshots(&self) -> Vec<MemberSnapshot> {
        let entries: Vec<(String, Arc<Mutex<AgentEntry>>)> = self
            .sub_agents
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
        let mut snapshots = Vec::with_capacity(entries.len());
        for (id, entry) in entries {
            let entry = entry.lock().await;
            snapshots.push(MemberSnapshot {
                id,
                name: entry.name.clone(),
                summary: entry.summary.clone(),
                runtime: entry.runtime.clone(),
                transition: entry.transition,
            });
        }
        snapshots
    }

    /// 把「id 或名字」解析成成员表里的规范 id（寻址点统一入口：
    /// send_to_sub_agent 主→子、release_agent、task_terminate）。id 命中优先；
    /// 否则按名字唯一匹配；都没有返回 None。主 agent 无名，只能按 "main" 命中
    async fn resolve_agent(&self, needle: &str) -> Option<String> {
        if needle == MAIN_ACTOR {
            return Some(MAIN_ACTOR.to_string());
        }
        if self.sub_agents.contains_key(needle) {
            return Some(needle.to_string());
        }
        if needle.is_empty() {
            return None;
        }
        let entries: Vec<(String, Arc<Mutex<AgentEntry>>)> = self
            .sub_agents
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
        for (id, entry) in entries {
            let entry = entry.lock().await;
            if !entry.name.is_empty() && entry.name == needle {
                return Some(id);
            }
        }
        None
    }

    /// 子 Agent 展示名在会话内是否已被占用。空名字表示无名，不参与冲突。
    pub(crate) async fn sub_agent_name_taken(&self, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        let entries: Vec<Arc<Mutex<AgentEntry>>> = self
            .sub_agents
            .iter()
            .map(|entry| entry.value().clone())
            .collect();
        for entry in entries {
            if entry.lock().await.name == name {
                return true;
            }
        }
        false
    }

    /// 成员的展示标签：有名用「名字」，无名回退 id。通知文案用
    async fn agent_label(&self, agent_id: &str) -> String {
        if agent_id == MAIN_ACTOR {
            return MAIN_ACTOR.to_string();
        }
        let Some(entry) = self.sub_agents.get(agent_id).map(|e| e.value().clone()) else {
            return agent_id.to_string();
        };
        let name = entry.lock().await.name.clone();
        if name.is_empty() {
            agent_id.to_string()
        } else {
            format!("「{name}」")
        }
    }

    async fn sub_runtimes(&self) -> Vec<Arc<Mutex<AgentRuntime>>> {
        let entries: Vec<Arc<Mutex<AgentEntry>>> = self
            .sub_agents
            .iter()
            .map(|entry| entry.value().clone())
            .collect();
        let mut runtimes = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Some(runtime) = entry.lock().await.runtime.clone() {
                runtimes.push(runtime);
            }
        }
        runtimes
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

    pub fn subscribe_metadata(&self) -> broadcast::Receiver<String> {
        self.metadata_tx.subscribe()
    }

    pub(crate) fn signal_metadata(&self) {
        let _ = self.metadata_tx.send(self.id.clone());
    }

    pub async fn agent_history(
        &self,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentHistoryPage, SnapshotError> {
        let log = if agent_id == MAIN_ACTOR {
            self.agent_message_log()
        } else {
            self.deps.agent_message_log(agent_id)
        };
        log.history_page(cursor, limit)
            .map_err(SnapshotError::Storage)
    }

    /// 组装下一次 Step 的只读上下文预览。
    pub async fn context_snapshot(&self, agent_id: &str) -> Result<ContextSnapshot, String> {
        let (runtime, tool_role) = if agent_id == MAIN_ACTOR {
            (self.runtime(), ToolRole::Main)
        } else {
            let entry = self
                .sub_agents
                .get(agent_id)
                .map(|entry| entry.value().clone())
                .ok_or_else(|| format!("agent {agent_id} 不存在"))?;
            let runtime = entry
                .lock()
                .await
                .runtime
                .clone()
                .ok_or_else(|| format!("agent {agent_id} 当前没有运行时"))?;
            (runtime, ToolRole::SubAgent)
        };
        let (agent_config, context_manager) = {
            let runtime = runtime.lock().await;
            (runtime.config.clone(), runtime.context_manager.clone())
        };
        let (model, model_window) = {
            let registry = self
                .deps
                .models
                .read()
                .unwrap_or_else(|error| error.into_inner());
            let model = if agent_config.model.is_empty() {
                registry.default_model().to_string()
            } else {
                agent_config.model.clone()
            };
            let model_window = registry.context_budget(&model);
            (model, model_window)
        };
        let context_budget = {
            let limits = self
                .deps
                .context_limits
                .read()
                .unwrap_or_else(|error| error.into_inner());
            effective_context_budget(
                if agent_id == MAIN_ACTOR {
                    AgentKind::Main
                } else {
                    AgentKind::Sub
                },
                model_window,
                &limits,
            )
        };
        let cm = context_manager.lock().await;
        let user_context = cm.user_context().clone();
        let preview = cm
            .preview(crate::agent::context::PreviewRequest {
                user_context,
                agent_config,
                tools: self.deps.tools.clone(),
                tool_role,
                context_budget,
            })
            .await?;
        let mut messages = Vec::new();
        let entries = preview
            .context
            .entries
            .iter()
            .cloned()
            .map(|entry| match entry {
                crate::agent::context::ContextEntry::System(content) => {
                    SnapshotEntry::System(content)
                }
                crate::agent::context::ContextEntry::ToolSet(tool_set) => {
                    SnapshotEntry::ToolSet(ContextToolSet {
                        generation: tool_set.generation(),
                        deferred_apps: tool_set.deferred_app_ids().to_vec(),
                        tools: tool_set
                            .defs()
                            .iter()
                            .map(|tool| ContextToolDefinition {
                                name: tool.name.clone(),
                                description: tool.description.clone(),
                                input_schema: tool.input_schema.clone(),
                            })
                            .collect(),
                    })
                }
                crate::agent::context::ContextEntry::Runtime { initial, content } => {
                    SnapshotEntry::Runtime(ContextRuntime { initial, content })
                }
                crate::agent::context::ContextEntry::Hook(message) => SnapshotEntry::Hook(message),
                crate::agent::context::ContextEntry::Message(message) => {
                    messages.push(message.clone());
                    SnapshotEntry::Message(message)
                }
            })
            .collect();
        let environment_count = preview
            .context
            .entries
            .iter()
            .filter(|entry| entry.context_type() == wem_protocol::context::ContextType::Environment)
            .count();
        let index = crate::agent::message_index::MessageIndex::from_messages(&messages);
        Ok(ContextSnapshot {
            session_id: self.id.clone(),
            agent_id: agent_id.to_string(),
            model,
            entries,
            stats: ContextEntryStats {
                environment_count,
                message_count: index.message_count,
                message_by_kind: index.by_kind.into_iter().collect(),
                message_by_sender: index.by_sender.into_iter().collect(),
            },
            tokens: ContextTokenUsage {
                system: preview.usage.system_tokens,
                tools: preview.usage.tools_tokens,
                runtime: preview.usage.runtime_tokens,
                hooks: preview.usage.hooks_tokens,
                messages: preview.usage.messages_tokens,
                total: preview.usage.used,
                budget: preview.usage.max,
                tools_over_budget: preview.usage.tools_over_budget,
            },
            compact: preview.usage.compact,
            last_usage: preview.usage.last_usage,
            recent_usage: preview.usage.recent_usage,
        })
    }

    /// 构造可订阅的 Agent 快照。历史来自 AgentMessageLog，而不是模型上下文窗口。
    pub async fn agent_snapshot(
        &self,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentSnapshot, SnapshotError> {
        let history = self.agent_history(agent_id, cursor, limit).await?;
        let (kind, parent, name, summary, runtime) = if agent_id == MAIN_ACTOR {
            (
                AgentKind::Main,
                None,
                self.main_agent.name.clone(),
                self.main_agent.summary.clone(),
                Some(self.runtime()),
            )
        } else {
            let entry = self
                .sub_agents
                .get(agent_id)
                .map(|entry| entry.value().clone())
                .ok_or_else(|| SnapshotError::NotFound(format!("agent {agent_id}")))?;
            let entry = entry.lock().await;
            (
                AgentKind::Sub,
                Some(MAIN_ACTOR.to_string()),
                entry.name.clone(),
                entry.summary.clone(),
                entry.runtime.clone(),
            )
        };
        let lifecycle = match runtime.as_ref() {
            None => AgentMembershipState::Hibernated,
            Some(runtime) => {
                if !runtime.lock().await.is_busy() {
                    AgentMembershipState::Idle
                } else {
                    AgentMembershipState::Active
                }
            }
        };
        let stream = self
            .agent_stream(agent_id)
            .await
            .ok_or_else(|| SnapshotError::NotFound(format!("agent {agent_id} 的事件流")))?;
        let (config, run_state, context_usage, pending_approval, pending_question) =
            if let Some(runtime) = runtime.as_ref() {
                // 先读运行时、放锁，再单独锁上下文管理器：压缩会在 cm 锁内跨网络
                // await（最长 120s），若这里持着 runtime 锁等 cm，start_chat /
                // abort / 通知注入会一起卡住
                let (config, run_state, cm, pending_approval, pending_question) = {
                    let rt = runtime.lock().await;
                    let (pending_approval, pending_question) = match &rt.pending_interaction {
                        Some(PendingInteraction::Approval(p)) => (
                            Some(PendingApprovalSnapshot {
                                approval_id: p.approval_id.clone(),
                                tool_name: p.tool_name.clone(),
                                args: p.args.clone(),
                                message: p.message.clone(),
                                reason: p.reason.clone(),
                                suggestions: p.suggestions.clone(),
                            }),
                            None,
                        ),
                        Some(PendingInteraction::Question(q)) => (
                            None,
                            Some(PendingQuestionSnapshot {
                                questions: q.questions.clone(),
                                auto_resolution_ms: q.auto_resolution_ms,
                            }),
                        ),
                        None => (None, None),
                    };
                    (
                        rt.config.clone(),
                        rt.state,
                        rt.context_manager.clone(),
                        pending_approval,
                        pending_question,
                    )
                };
                let snap = cm.lock().await.snapshot();
                (
                    config,
                    run_state,
                    AgentUsageSnapshot {
                        input_tokens: snap.last_usage.input_tokens,
                        output_tokens: snap.last_usage.output_tokens,
                        cached_input_tokens: snap.last_usage.cached_input_tokens,
                        cache_creation_input_tokens: snap.last_usage.cache_creation_input_tokens,
                        context_used: snap.used,
                        context_max: snap.max,
                    },
                    pending_approval,
                    pending_question,
                )
            } else {
                let config = self
                    .deps
                    .db
                    .as_ref()
                    .and_then(|db| crate::repo::agent_repo::get_config(db, agent_id))
                    .unwrap_or_default();
                (
                    config,
                    AgentRunState::Idle,
                    AgentUsageSnapshot::default(),
                    None,
                    None,
                )
            };
        let last_run = history.entries.iter().rev().find_map(|entry| match entry {
            AgentHistoryEntry::RunEnded { run, .. } => Some(run.clone()),
            _ => None,
        });
        Ok(AgentSnapshot {
            session_id: self.id.clone(),
            agent_id: agent_id.to_string(),
            kind,
            parent,
            name,
            summary,
            lifecycle,
            run_state,
            config,
            history,
            stream_epoch: stream.epoch().to_string(),
            last_seq: stream.last_seq(),
            pending_approval,
            pending_question,
            usage: context_usage,
            last_run,
        })
    }

    /// 从配置派生工作空间归属：全局助手不归项目（None），
    /// 其余取规范化后的 working_dir（空串视为无归属）
    pub(crate) fn derive_workspace(config: &AgentConfig) -> Option<String> {
        if config.is_global {
            return None;
        }
        let ws = config.working_dir.to_string_lossy().into_owned();
        if ws.is_empty() { None } else { Some(ws) }
    }

    /// 会话全景：成员表（子 agent）+ 统一任务表（后台命令/持久进程）
    pub async fn roster(&self) -> SessionRoster {
        // 快照后锁外读状态：成员表的读锁不跨 await（跨了会堵住同分片的
        // 写操作——spawn / complete / cancel 全排队）
        let main_runtime = self.runtime();
        let snapshot = self.sub_snapshots().await;
        // 每个 agent 名下仍在跑的后台任务数：runtime 状态为 Idle 但还有任务在跑，
        // 与真正空闲是两回事——休眠判定与界面展示都靠它区分
        let mut running_tasks: std::collections::HashMap<String, u32> =
            std::collections::HashMap::new();
        for task in self.execution.tasks.list() {
            if matches!(task.status, crate::agent::tasks::TaskStatus::Running) {
                *running_tasks.entry(task.agent_id.clone()).or_default() += 1;
            }
        }
        let (main_status, main_config_model) = {
            let rt = main_runtime.lock().await;
            (rt.state.as_str().to_string(), rt.config.model.clone())
        };
        let main_model = self.effective_model(&main_config_model);
        let mut sub_agents = Vec::new();
        for m in snapshot {
            // 状态与模型同源：有运行时在 rt 锁内一次取齐；休眠成员（runtime
            // 已销毁）状态由 None 直接表达，模型从持久层读——唤醒路径读的
            // 也是这份配置，界面显示与真正生效必须是同一份
            let (runtime_status, config_model) = match &m.runtime {
                Some(rt) => {
                    let rt = rt.lock().await;
                    (rt.state.as_str().to_string(), rt.config.model.clone())
                }
                None => ("hibernated".to_string(), self.stored_agent_model(&m.id)),
            };
            // 在途的取消/释放压过运行时状态：它描述的正是「即将结束」
            let status = match m.transition {
                Some(AgentTransition::Cancel) => "cancelling".to_string(),
                Some(AgentTransition::Release) => "releasing".to_string(),
                None => runtime_status,
            };
            let owned = running_tasks.get(&m.id).copied().unwrap_or(0);
            sub_agents.push(RosterEntry {
                id: m.id.clone(),
                agent_id: Some(m.id),
                name: m.name,
                summary: m.summary,
                status,
                model: self.effective_model(&config_model),
                running_tasks: owned,
            });
        }
        let roster = SessionRoster {
            main_agent: RosterEntry {
                id: MAIN_ACTOR.to_string(),
                agent_id: Some(MAIN_ACTOR.to_string()),
                name: String::new(),
                summary: main_status.clone(),
                status: main_status,
                model: main_model,
                running_tasks: running_tasks.get(MAIN_ACTOR).copied().unwrap_or(0),
            },
            sub_agents,
            tasks: self
                .execution
                .tasks
                .list_active()
                .into_iter()
                .map(|r| RosterEntry {
                    status: r.status.label(),
                    id: r.id.clone(),
                    agent_id: Some(r.agent_id.clone()),
                    name: String::new(),
                    summary: format!("[{}] {}", r.kind.label(), r.summary),
                    // 后台命令不跑模型：这里是「这一行没有模型」的如实留空
                    model: String::new(),
                    running_tasks: 0,
                })
                .collect(),
        };
        // 占用摘要写回上下文管理器：环境采集在组装链路里看不到会话成员，
        // 这份摘要由它带进环境层（一变就走尾部增量，不打断对话）
        let (used, max) = self.sub_pool_usage();
        let summary = if used == 0 {
            String::new()
        } else {
            let hibernated = self
                .sub_agents
                .iter()
                .filter(|e| e.value().try_lock().map(|entry| entry.runtime.is_none()).unwrap_or(false))
                .count();
            let mut text = format!("{used}/{max}");
            if hibernated > 0 {
                text.push_str(&format!("（{hibernated} hibernated）"));
            }
            text
        };
        // 只在拿得到锁时写：roster 是高频调用（每次元数据推送都会走），
        // 为了一行环境摘要去排运行时的锁不值得——错过这轮，下一轮补上
        if let Ok(runtime) = self.runtime().try_lock() {
            let cm = runtime.context_manager.clone();
            drop(runtime);
            if let Ok(mut cm) = cm.try_lock() {
                cm.set_agent_roster(summary);
            }
        }
        roster
    }

    /// 配置里的 model 字段 → 实际生效的模型名。空串落默认的判据只在
    /// registry::resolve_window 一处；roster 交给界面的是真实模型名，
    /// 不是可能为空的原始配置值
    fn effective_model(&self, config_model: &str) -> String {
        let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
        registry.resolve_window(config_model).0.to_string()
    }

    /// 休眠成员的模型从持久层读：runtime 已销毁，agents 表里的配置就是它的
    /// 全部状态（唤醒路径读的也是这同一份）
    fn stored_agent_model(&self, agent_id: &str) -> String {
        self.deps
            .db
            .as_ref()
            .and_then(|db| crate::repo::agent_repo::get_config(db, agent_id))
            .map(|config| config.model)
            .unwrap_or_default()
    }

    // ─── 执行（起一轮 / 打断 / 审批 / 压缩 / 后台回流）────────

    /// 启动一轮对话。在线事件只进入本 Agent 的显式订阅流，不经过全局广播。
    /// 门检在锁内原子完成：忙拒绝 / 幂等重试放行 / 空闲置 Running + 换令牌
    /// 起一轮对话。空闲 → 直接开工；忙（Running/WaitingForUser）→ 按
    /// delivery 入队等待消费（02 末节：SessionBusy 只留给会话已销毁场景）。
    /// delivery 缺省 followUp（干完手头的再接）；steer = 下一个 step 生效
    pub async fn start_chat(
        &self,
        user_msg: String,
        request_id: Option<String>,
        delivery: Option<wem_protocol::session::DeliveryMode>,
        attachments: Vec<String>,
    ) -> Result<(), StartChatError> {
        let run_lease = self.work_lease().await.ok_or(StartChatError::SessionBusy)?;
        let runtime = self.runtime();
        // 先构造完整消息（文本 + 物化附件；含文件 IO，锁外做一次，
        // 忙时入队与闲时直发共用）。文本空且无有效附件 = 无事发生
        let Some(message) = self.build_user_message(user_msg, &attachments).await else {
            return Ok(());
        };
        let normalized_request_id = normalize_request_id(request_id);
        // 幂等判定（只用户消息带 request_id）：已处理过 → 拒绝重复；
        // 正在处理的同一条重试 → 放行（重试方订阅本 agent 的显式事件流即可收到结果）
        {
            let rt = runtime.lock().await;
            if let Some(req_id) = normalized_request_id.as_deref() {
                if rt.is_request_processed(req_id) {
                    return Err(StartChatError::DuplicateRequestId);
                }
                if rt.active_request_id() == Some(req_id) {
                    return Ok(());
                }
            }
        }

        // 用户输入 = 重新参与：唤醒预算重置（新一轮对话开始）
        self.wake_budget
            .store(WAKE_BUDGET_DEFAULT, std::sync::atomic::Ordering::Release);

        // 唯一入口：忙闲由执行体判定——忙则入队（这里只补一条排队提示），
        // 空闲则起一轮（run 结束即回 Idle，无完成回调）
        let mode = delivery.unwrap_or_default();
        let outcome = AgentRuntime::deliver(
            &runtime,
            &self.id,
            Delivery {
                message,
                source: wem_protocol::session::InboundSource::User,
                mode,
                request_id: normalized_request_id,
                on_done: None,
                run_lease: Some(run_lease),
                wake: true,
            },
        )
        .await;
        // 排队回执不发 SystemNotice：InputQueued 事件已携带排队信息（id / 文本 /
        // 来源 / 档位），TUI 的排队区据此渲染——再发一条文本通知就是同一事实
        // 走两条路，客户端还得靠猜前缀过滤（此前正是这样）
        outcome.map_err(StartChatError::EventLog)?;
        self.signal_metadata();
        Ok(())
    }

    /// 撤回一条排队输入（回退编辑）：从 runtime 队列摘除、落销账事件
    ///（InputClaimed，重放/崩溃恢复不再重投），返回文本供客户端放回输入框。
    /// 只回文本——排队中的图片附件不随撤回返还（边缘场景，注释在此说明）
    pub async fn dequeue_input(&self, id: &str) -> Result<String, String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能撤回排队输入".to_string())?;
        let persist: InputPersistFn = self
            .deps
            .main_input_persist_fn(main_agent_key(&self.id), self.id.clone());
        let (text, source) = {
            let runtime = self.runtime();
            let mut rt = runtime.lock().await;
            if !rt.pending.iter().any(|item| item.id == id) {
                return Err("排队条目不存在（可能已被消费）".to_string());
            }
            // 先销账、后摘队列：persist 失败（DB 层故障）提前返回时内存未动，
            // 账本与队列保持一致——重装载不会把已撤回的输入复活。确认存在
            // 与销账在同一把 runtime 锁内，中间没有消费窗口
            persist(InputCommand::Claim {
                ids: vec![id.to_string()],
            })?;
            let Some(input) = rt.dequeue(id) else {
                // 同一把锁内刚确认存在，dequeue 必定命中
                unreachable!("已确认条目存在，dequeue 不可能落空");
            };
            (
                input.message.text_content().unwrap_or_default().to_string(),
                input.source,
            )
        };
        let _ = self.event_tx.send(AgentEvent::InputClaimed {
            id: id.to_string(),
            source,
        });
        self.signal_metadata();
        Ok(text)
    }

    /// 构造用户消息：文本 + 附件（物化进会话数据目录）。附件全无效时退化为
    /// 纯文本消息；文本空且无有效附件时返回 None（调用方跳过，无事发生）
    async fn build_user_message(
        &self,
        user_msg: String,
        attachments: &[String],
    ) -> Option<Message> {
        if attachments.is_empty() {
            return (!user_msg.trim().is_empty()).then_some(Message::user(user_msg));
        }
        let paths = self.materialize_uploads(attachments).await;
        let mut content: Vec<wem_protocol::message::ContentBlock> = Vec::new();
        if !user_msg.trim().is_empty() {
            content.push(wem_protocol::message::ContentBlock::Text { text: user_msg });
        }
        for p in paths {
            content.push(wem_protocol::message::ContentBlock::Image { path: p });
        }
        (!content.is_empty()).then_some(Message::from_parts(
            MessageSender::new(MessageSender::USER),
            MessageKind::User,
            content,
        ))
    }

    /// 附件物化：复制进会话数据目录（原路径可能被移动/删除，历史里的图要
    /// 长期可引用）。仅接受图片扩展名；失败的跳过
    async fn materialize_uploads(&self, attachments: &[String]) -> Vec<String> {
        let dir = wem_protocol::paths::session_dir(&self.id).join("uploads");
        if tokio::fs::create_dir_all(&dir).await.is_err() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for a in attachments {
            let src = std::path::Path::new(a);
            let Some(ext) = src
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
            else {
                continue;
            };
            if wem_protocol::message::ContentBlock::image_media_type(&src.to_string_lossy())
                .is_none()
            {
                continue;
            }
            let dst = dir.join(format!("{}.{}", uuid::Uuid::new_v4().simple(), ext));
            if tokio::fs::copy(src, &dst).await.is_ok() {
                out.push(dst.to_string_lossy().into_owned());
            }
        }
        out
    }

    /// 中止当前正在进行的轮次：取消的是 runtime 里「这一轮」的令牌，不是
    /// 会话本身——下一轮 start 会换新令牌，会话可继续用
    pub async fn abort(&self) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭".to_string())?;
        let runtime = self.runtime();
        let persist: InputPersistFn = self
            .deps
            .main_input_persist_fn(main_agent_key(&self.id), self.id.clone());
        let cleared = {
            let mut rt = runtime.lock().await;
            rt.cancel.cancel();
            // abort 语义：清「并入当前轮」的（过时的即时纠正没有意义），
            // 留「等本轮结束」的（下次显式 send 时按序消费，不自动续跑）
            // 状态归位交给 run 自己退出时完成（spawn 任务的 generation 守卫
            // 挡住迟到写）；在这里提前置 Idle 会让新 run 与未退出的旧 run
            // 并发跑同一个 runtime
            //
            // 销账先于摘队列（与 dequeue_input 同一纪律）：先在同一把锁内
            // 点名这批条目、整批一次销账——persist 失败提前返回时队列未动，
            // 账本与内存一致，重装载不会把被丢弃的消息复活；销账成功后再
            // 摘，摘掉的必然就是刚销账的这批（deliver 想插队也得先过这把锁）
            let ids: Vec<String> = rt
                .pending
                .iter()
                .filter(|item| item.timing == crate::agent::runtime::DeliveryTiming::NextStep)
                .map(|item| item.id.clone())
                .collect();
            if ids.is_empty() {
                Vec::new()
            } else {
                persist(InputCommand::Claim { ids })?;
                rt.clear_next_step()
            }
        };
        // 被清的条目逐条广播：不广播则客户端的排队条永远挂着
        for (id, source) in cleared {
            let _ = self.event_tx.send(AgentEvent::InputClaimed { id, source });
        }
        self.signal_metadata();
        Ok(())
    }

    /// 检索客户端当前时间线；压缩边界保留，清空与回退已经应用。
    pub fn search_history(&self, query: &str, limit: usize) -> Vec<String> {
        self.agent_message_log()
            .search_timeline(query, limit)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|message| message.text_content().map(str::to_string))
            .collect()
    }

    /// 列出本会话的编辑快照点（/rewind 的列表数据源；按时间倒序）
    pub fn list_snapshots(&self) -> Vec<(String, crate::agent::sessions::SnapshotManifest)> {
        crate::agent::sessions::SnapshotStore::new(&self.id).list_points()
    }

    /// 当前可用的统一回退点：先从有效对话派生安全边界，再把该轮编辑快照
    /// 绑定到最近的用户消息边界。快照时间晚于用户消息、早于下一次用户输入，
    /// 因此恢复语义是“保留这次请求，撤掉这轮执行过程与文件改动”。
    fn bound_rewind_candidates(
        &self,
    ) -> Result<Vec<crate::repo::session_repo::RewindCandidate>, String> {
        let mut candidates = self.agent_message_log().rewind_candidates()?;
        let mut snapshots = self.list_snapshots();
        snapshots.reverse();
        for (point_id, manifest) in snapshots {
            let Some(target) = candidates
                .iter_mut()
                .filter(|point| {
                    point.point.kind == RewindPointKind::UserMessage
                        && point.point.created_at <= manifest.created_at
                })
                .max_by_key(|point| point.target_seq)
            else {
                continue;
            };
            target.point.snapshot_point = Some(point_id);
            target.point.files = manifest.files.into_iter().map(|entry| entry.path).collect();
        }
        Ok(candidates)
    }

    pub fn list_rewind_points(&self) -> Vec<RewindPoint> {
        self.bound_rewind_candidates()
            .unwrap_or_default()
            .into_iter()
            .map(|candidate| candidate.point)
            .collect()
    }

    fn rewind_candidate(
        &self,
        point_id: &str,
    ) -> Result<Option<crate::repo::session_repo::RewindCandidate>, String> {
        let candidates = self.bound_rewind_candidates()?;
        Ok(candidates
            .into_iter()
            .find(|candidate| candidate.point.id == point_id))
    }

    /// 终止长任务（/agents 面板的终止键；与模型侧 task_terminate 同一停止入口——
    /// 登记行自带 stop，工具域与 UI 不按种类分派）
    pub async fn terminate_task(&self, task_id: &str) -> Result<bool, String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能终止任务".to_string())?;
        let row = self
            .execution
            .tasks
            .find(task_id)
            .ok_or_else(|| format!("任务不存在：{task_id}"))?;
        if row.status.is_terminal() {
            return Ok(false); // 已结束：幂等空操作
        }
        match &row.stop {
            Some(stop) => Ok(stop.stop().await),
            None => Err("该任务没有停止入口".to_string()),
        }
    }

    /// 列工作目录（或其中某子目录）的一层内容（session.list_files RPC；
    /// webview 的 @ 文件候选数据源）。只允许工作目录内；隐藏文件跳过
    ///（对齐桌面端 fs:readdir 的行为）；一层最多 200 条
    pub async fn list_files(
        &self,
        subdir: Option<&str>,
    ) -> Result<Vec<super::types::DirEntryInfo>, String> {
        let runtime = self.runtime();
        let wd = {
            let rt = runtime.lock().await;
            rt.config.working_dir.clone()
        };
        let wd = tokio::fs::canonicalize(&wd)
            .await
            .map_err(|e| format!("读取工作目录失败：{e}"))?;
        let requested = match subdir {
            Some(s) if !s.is_empty() => {
                // 相对 = 工作目录下；绝对 = 原样（仍须在工作目录内——
                // webview 的 readdir 调用面传绝对路径）
                let p = std::path::Path::new(s);
                let joined = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    wd.join(p)
                };
                // 越界检查（.. 组件与包含性）——与编辑守卫同一纪律
                if joined
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
                    || !joined.starts_with(&wd)
                {
                    return Err("路径在工作目录之外".to_string());
                }
                joined
            }
            _ => wd.clone(),
        };
        let base = tokio::fs::canonicalize(&requested)
            .await
            .map_err(|e| format!("读取目录失败：{e}"))?;
        if !base.starts_with(&wd) {
            return Err("路径在工作目录之外".to_string());
        }
        let mut entries = tokio::fs::read_dir(&base)
            .await
            .map_err(|e| format!("读取目录失败：{e}"))?;
        let mut out = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            // 隐藏文件跳过（与桌面端 main 的 fs:readdir 一致）
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(ft) = entry.file_type().await else {
                continue;
            };
            out.push(super::types::DirEntryInfo {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: entry.path().to_string_lossy().into_owned(),
                is_directory: ft.is_dir(),
                is_file: ft.is_file(),
            });
            if out.len() >= 400 {
                break;
            }
        }
        // 先排序再截断（目录在前，同组按名排序——与桌面端一致）。
        // 先截后排只对任意子集成立：目录多时截断发生在 readdir 顺序里，
        // 排在后面的文件整组被漏掉
        out.sort_by(|a, b| {
            b.is_directory
                .cmp(&a.is_directory)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        out.truncate(200);
        Ok(out)
    }

    /// 读长任务输出（观察视图的查看入口；与模型侧 task_output 同一读入口）。
    /// offset = None 从头读（首拉）；Some(n) 从第 n 字符起（增量）。
    /// 输出源各按自身语义：文件按偏移跳过、持久进程忽略偏移给新产出、
    /// 存档给当前尾部
    pub async fn read_task_output(
        &self,
        task_id: &str,
        offset: Option<usize>,
    ) -> Result<TaskOutputResult, String> {
        let row = self
            .execution
            .tasks
            .find(task_id)
            .ok_or_else(|| format!("任务不存在：{task_id}"))?;
        match &row.output {
            Some(src) => {
                let output = src.read(offset).await;
                let has_output = output.is_some();
                Ok(TaskOutputResult {
                    output: output.unwrap_or_default(),
                    has_output,
                })
            }
            None => Err("该任务没有可读输出".to_string()),
        }
    }

    /// 恢复编辑快照：先把当前状态另存为可再撤销点，再写回旧文件。
    /// 只做文件侧动作，不写对话事实；调用方决定这是纯文件回退还是统一回退。
    fn restore_snapshot(&self, point: &str) -> Result<usize, String> {
        let store = crate::agent::sessions::SnapshotStore::new(&self.id);
        let manifest = store
            .list_points()
            .into_iter()
            .find(|(id, _)| id == point)
            .map(|(_, manifest)| manifest)
            .ok_or_else(|| format!("快照点不存在：{point}"))?;
        if let Some(undo) = store.open_point() {
            for entry in &manifest.files {
                store.save_file(&undo, std::path::Path::new(&entry.path));
            }
        }
        store.restore(point)
    }

    /// 纯文件快照回退。模型会收到一条系统消息，但对话投影不截断。
    pub async fn rewind_to_snapshot(&self, point: &str) -> Result<usize, String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能回退快照".to_string())?;
        let restored = self.restore_snapshot(point)?;
        // 撤销是重要状态变化：告知模型（它对自己改动被撤销应有感知，
        // 否则会基于错误认知继续干活）与 UI
        let notice = format!("已撤销到快照点 {point}（恢复 {restored} 个文件；本次撤销可再撤销）");
        // 持久事实：模型在后续轮次也要知道自己改动的文件被回退了
        let msg = Message::from_parts(
            MessageSender::new(MessageSender::SYSTEM),
            MessageKind::Notice,
            vec![wem_protocol::message::ContentBlock::Text {
                text: notice.clone(),
            }],
        );
        self.agent_message_log().append(&msg)?;
        // 内存窗口同步：主 agent 立即看到这条系统消息
        {
            let runtime = self.runtime();
            let rt = runtime.lock().await;
            rt.context_manager.lock().await.append_message(msg);
        }
        let _ = self
            .event_tx
            .send(AgentEvent::SystemNotice { text: notice });
        Ok(restored)
    }

    /// 对话回退（rewind）：把有效历史截回 target_seq（含），之后可以继续聊。
    /// 只追加一条 Rewound 事件，不物理删除任何行——旧消息仍在盘上，派生时被
    /// 折叠掉。回退前校验：会话空闲、目标落在已有事件之前、截断点不拆散工具配对。
    pub async fn rewind_conversation(&self, point_id: &str, reason: &str) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能回退对话".to_string())?;
        // 全程持有主运行锁：从空闲检查到内存窗口重建之间不允许新 Run 插进来。
        // 回退会改变“哪些事实属于当前世界”，与执行现场交错会出现旧任务写新视图。
        let runtime = self.runtime();
        let rt = runtime.lock().await;
        if rt.is_busy() {
            return Err(format!(
                "会话正在运行（{:?}），先等这轮结束再回退",
                rt.state
            ));
        }
        if !rt.pending.is_empty() {
            return Err("还有排队中的输入，先处理或撤回再回退".to_string());
        }
        if rt.pending_interaction.is_some() {
            return Err("还有待处理的审批或提问，先处理再回退".to_string());
        }
        if self
            .execution
            .tasks
            .list()
            .iter()
            .any(|task| matches!(task.status, crate::agent::tasks::TaskStatus::Running))
        {
            return Err("还有正在运行的后台任务，先终止或等它结束再回退".to_string());
        }
        if !self.sub_agents.is_empty() {
            return Err("还有未释放子 agent，先释放后再回退".to_string());
        }

        let history = self.agent_message_log();
        let candidate = self
            .rewind_candidate(point_id)?
            .ok_or_else(|| format!("回退点不存在或已失效：{point_id}"))?;
        let target_seq = candidate.target_seq;
        let snapshot_point = candidate.point.snapshot_point;
        let max = history
            .max_seq()?
            .ok_or_else(|| "会话还没有可回退的事件".to_string())?;
        if target_seq < 0 || target_seq > max {
            return Err(format!(
                "回退点必须是已有事件（当前最大序号 {max}，目标 {target_seq}）"
            ));
        }
        if !history.rewind_target_visible(target_seq)? {
            return Err("回退点不在当前对话里，不能复活已被回退的内容".to_string());
        }

        // 截断后的模型视角要先检查工具配对：拆散 tool_use↔tool_result 会让
        // Anthropic/DeepSeek 端点 400
        let projected = history.effective_messages_up_to(target_seq)?;
        if !crate::repo::session_repo::tool_pairs_complete(&projected) {
            return Err(
                "回退点落在一次工具调用的中间，会拆散工具调用与结果；换到本轮开始前".to_string(),
            );
        }

        let store = crate::agent::sessions::SnapshotStore::new(&self.id);
        let restore = match snapshot_point.as_ref() {
            Some(point) => {
                let (intent, restored) = store.begin_restore(point, target_seq, max)?;
                Some((intent, restored))
            }
            None => None,
        };
        let restored_files = restore.as_ref().map_or(0, |(_, count)| *count);

        // 模型也需要知道用户放弃了后续走向；这条消息随 Rewound 之后进入
        // 新的有效视图，不包含被回退掉的未来内容。
        let notice = Message::from_parts(
            MessageSender::new(MessageSender::SYSTEM),
            MessageKind::Notice,
            vec![wem_protocol::message::ContentBlock::Text {
                text: if restored_files == 0 {
                    "对话已回退到指定位置，后续内容不再作为上下文。".to_string()
                } else {
                    format!(
                        "对话已回退到指定位置，并恢复 {restored_files} 个文件；后续内容不再作为上下文。"
                    )
                },
            }],
        );

        if let Err(error) = history.write(&HistoryWrite::Rewind {
            target_seq,
            snapshot_point,
            reason: reason.to_string(),
            notice,
        }) {
            if let Some((intent, _)) = restore {
                if let Err(rollback_error) = store.rollback_restore_intent(&intent) {
                    tracing::error!(session = %self.id, %rollback_error, "回退失败后恢复文件失败");
                } else {
                    store.finish_restore(&intent);
                }
            }
            return Err(error);
        }
        if let Some((intent, _)) = restore {
            store.finish_restore(&intent);
        }

        // 内存窗口同步：清空计量 / 压缩状态后填入回退后的有效视图
        let new_view = history.effective_messages()?;
        let mut cm = rt.context_manager.lock().await;
        cm.clear_conversation();
        cm.set_messages(new_view);

        let _ = self.event_tx.send(AgentEvent::SystemNotice {
            text: if restored_files == 0 {
                "已回退对话，被回退的内容不再进入后续上下文".to_string()
            } else {
                format!("已回退对话，并恢复 {restored_files} 个文件")
            },
        });
        Ok(())
    }

    /// 审批决定路由：挂起者可能是主 agent，也可能是任一子 agent。
    /// approval_id 是唯一路由键；只命中和它完全相等的 pending 槽，不按
    /// “第一个挂起项”猜测。
    pub async fn resolve_permission(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ResolvePermissionError> {
        let _lease = self
            .work_lease()
            .await
            .ok_or(ResolvePermissionError::ApprovalChannelClosed)?;
        let main_rt = self.runtime();
        {
            let mut rt = main_rt.lock().await;
            let matched = matches!(
                rt.pending_interaction.as_ref(),
                Some(PendingInteraction::Approval(pending)) if pending.approval_id == approval_id
            );
            if matched {
                let Some(PendingInteraction::Approval(pending)) = rt.pending_interaction.take()
                else {
                    unreachable!("matched pending approval must exist");
                };
                if rt.state == AgentRunState::WaitingForUser {
                    rt.set_state(AgentRunState::Running);
                }
                return pending
                    .tx
                    .send(decision)
                    .map_err(|_| ResolvePermissionError::ApprovalChannelClosed);
            }
        }

        let sub_runtimes = self.sub_runtimes().await;
        for sub_rt in sub_runtimes {
            let mut rt = sub_rt.lock().await;
            let matched = matches!(
                rt.pending_interaction.as_ref(),
                Some(PendingInteraction::Approval(pending)) if pending.approval_id == approval_id
            );
            if !matched {
                continue;
            }
            let Some(PendingInteraction::Approval(pending)) = rt.pending_interaction.take() else {
                unreachable!("matched pending approval must exist");
            };
            if rt.state == AgentRunState::WaitingForUser {
                rt.set_state(AgentRunState::Running);
            }
            return pending
                .tx
                .send(decision)
                .map_err(|_| ResolvePermissionError::ApprovalChannelClosed);
        }
        Err(ResolvePermissionError::NoPendingApproval)
    }

    /// 回答提问（ask_user 的回执入口，RPC session.resolve_question 调用）：
    /// answers = 每问的答案（按 id 映射）；None = 用户放弃（按未回答处理——
    /// 挂起通道直接关闭，等待端得「未回答」）。工具只给主 agent，挂起槽
    /// 只在主 runtime——不必像审批那样遍历成员表
    pub async fn resolve_question(
        &self,
        answers: Option<Vec<wem_protocol::event::QuestionAnswer>>,
    ) -> Result<(), ResolveQuestionError> {
        let _lease = self
            .work_lease()
            .await
            .ok_or(ResolveQuestionError::QuestionChannelClosed)?;
        let main_rt = self.runtime();
        let pending = {
            let mut rt = main_rt.lock().await;
            let Some(PendingInteraction::Question(pending)) = rt.pending_interaction.take() else {
                return Err(ResolveQuestionError::NoPendingQuestion);
            };
            if rt.state == AgentRunState::WaitingForUser {
                rt.set_state(AgentRunState::Running);
            }
            pending
        };
        match answers {
            Some(a) => pending
                .tx
                .send(a)
                .map_err(|_| ResolveQuestionError::QuestionChannelClosed),
            // 放弃：drop 发送端 → 等待端 recv 失败 → 「未回答」。不是错误
            None => Ok(()),
        }
    }

    /// 手动触发压缩（/compact 命令用）。走与自动压缩同一条 compact 管线。
    /// 与执行互斥：自动压缩在执行间隙执行，手动压缩必须避开进行中的
    /// 执行——检查与占位在同一把 runtime 锁内完成（start_chat 的检查+置
    /// Running 也在锁内），压缩期间新执行被 SessionBusy 拒绝
    pub async fn force_compact(&self) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能压缩".to_string())?;
        let runtime = self.runtime();
        let cm = {
            let mut rt = runtime.lock().await;
            if rt.is_busy() || !rt.pending.is_empty() {
                return Err("会话空闲且没有排队输入后才能压缩".to_string());
            }
            // 占位（不发事件）：压缩期间 start_chat 因 Running 拒绝新执行
            rt.set_state(AgentRunState::Running);
            rt.context_manager.clone()
        };
        // 占位必须由 RAII 收尾：这条 future 可能被取消（RPC 断开）或在压缩里
        // panic，天真的「末尾复位」一旦走不到，会话就永久停在 Running，
        // 之后用户消息只会静默入队、没有人起轮
        let placeholder = RunPlaceholder::new(runtime.clone());

        // 路由：policy.compact_model 优先（provider 成对换；对齐后台压缩的路由），
        // 未配置或查不到回退会话当前模型
        let agent_config = runtime.lock().await.config.clone();
        let session_model = agent_config.model.clone();
        let compact_model = cm.lock().await.policy().compact_model.clone();
        let route = {
            let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
            match compact_model.filter(|m| registry.resolve(m).is_some()) {
                Some(m) => registry.resolve_route(&m, &agent_config),
                None => registry.resolve_route(&session_model, &agent_config),
            }
        };
        let persist: PersistFn = self
            .deps
            .main_persist_fn(main_agent_key(&self.id), self.id.clone());
        let result = match route {
            Ok((_model, provider)) => cm.lock().await.compact(provider.as_ref(), &persist).await,
            Err(e) => Err(e),
        };
        // 正常路径同步复位（调用方紧接着就能起新一轮），并撤掉兜底
        runtime.lock().await.set_state(AgentRunState::Idle);
        placeholder.disarm();
        result
    }

    /// 清空对话（/clear）：先往流里写清空边界（持久事实），再清内存上下文。
    /// 只清内存会让「界面空了、恢复后又全回来」；只写事件不清内存则这一轮请求
    /// 还带着旧历史——曾经就是这样：清空后第一条消息仍撞同一个 400
    pub async fn clear_conversation(&self) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能清空".to_string())?;
        let runtime = self.runtime();
        {
            let rt = runtime.lock().await;
            if rt.is_busy() || !rt.pending.is_empty() {
                return Err("会话空闲且没有排队输入后才能清空".to_string());
            }
            let cm = rt.context_manager.clone();
            // 先放 runtime 锁再锁 cm：两把锁嵌套会在压缩占着 cm 时把
            // start_chat / 通知注入一起拖住
            drop(rt);
            self.agent_message_log().write(&HistoryWrite::Clear)?;
            cm.lock().await.clear_conversation();
        }
        Ok(())
    }

    /// 注入消息到主 agent 上下文并按需启动执行——所有非用户输入的
    /// 统一入口（通知监听 / 子 agent 落定汇报）。
    /// 忙（Running/WaitingForUser）：通知入队（上下文尾部可能有未闭合的
    /// tool_use，直接 append 会破坏配对相邻性），下一个 step 边界排干。
    /// 空闲：注入 + 起新执行。scheduled = 约定型触发（定时器），不受
    /// 连续唤醒预算管；自发型（任务完成）预算只数它。
    ///
    /// 投递档位用「并入当前轮」（NextStep）而不是「等本轮结束」：后台任务
    /// 完成、子 agent 交回都是**模型正在等的答案**——等整轮结束意味着本轮内
    /// 看不到，只能靠 task_output 反复轮询（浪费 token 且滞后）
    pub async fn inject_and_start(&self, notice: Notice) -> Result<(), String> {
        use wem_protocol::session::DeliveryMode;
        let run_lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能投递通知".to_string())?;
        let runtime = self.runtime();
        // 唤醒预算：空闲时自发型通知连续唤醒到次数即停——防自激循环
        //（01 阶段七 dsh 的教训）。预算耗尽仍要投递（内容不丢），只是不再
        // 起新轮，等下次有人带动；约定型（scheduled）是设定时的承诺，不进预算。
        // 不会唤醒的来源（任务进度）连预算都不碰：它只排队，等下次本来就
        // 要动起来时在边界看到
        let wake = notice.source.wakes()
            && (notice.source.is_scheduled()
                || self
                    .wake_budget
                    .fetch_update(
                        std::sync::atomic::Ordering::AcqRel,
                        std::sync::atomic::Ordering::Acquire,
                        |b| (b > 0).then_some(b - 1),
                    )
                    .is_ok());
        if !wake {
            tracing::info!(source = %notice.source.label(), "通知只入队、不唤醒");
        }

        // 注入消息统一由 Notice::to_message 构造（来源标签打头 + identity 定
        // 消息身份，模型据此区分「用户说的」与「机器报的」）——与子 agent
        // 投递路径共用同一份拼写
        let msg = notice.to_message();
        AgentRuntime::deliver(
            &runtime,
            &self.id,
            Delivery {
                message: msg,
                source: notice.source,
                mode: DeliveryMode::Steer,
                request_id: None,
                on_done: None,
                run_lease: Some(run_lease),
                wake,
            },
        )
        .await?;
        Ok(())
    }

    /// 把通知送到指定的 owner agent；None 或 main 走主 agent。
    pub async fn inject_notice(self: &Arc<Self>, notice: Notice) -> Result<(), String> {
        let target = notice.target_agent_id.clone();
        match target.as_deref() {
            None | Some(MAIN_ACTOR) => self.inject_and_start(notice).await,
            Some(target) => self.deliver_to_sub_agent(target, notice).await,
        }
    }

    /// daemon 退休前的交代：把仍在跑的后台任务写成一条历史消息。
    ///
    /// 进程一退，这些任务的监视就断了，下次启动只会看到 interrupted 状态位——
    /// 状态位不进上下文，模型因此只知道「任务没了」，不知道为什么。
    /// 这条消息补上原因，让下一轮能自己决定要不要重跑。返回写入的任务数。
    pub fn note_tasks_interrupted_by_retirement(&self) -> usize {
        let running = self.execution.tasks.running();
        let Some(message) =
            crate::agent::tasks::interruption_notice(&running)
        else {
            return 0;
        };
        match self.agent_message_log().write(&HistoryWrite::Message(message)) {
            Ok(()) => running.len(),
            Err(error) => {
                tracing::warn!(session = %self.id, %error, "退休前写后台任务中断说明失败");
                0
            }
        }
    }

    // ─── 查询与设置 ──────────────────────────────────────────

    /// 用户上下文更新（归 ContextManager——环境层）
    pub async fn update_user_context(&self, ctx: UserContext) -> Result<(), UpdateContextError> {
        let _lease = self
            .work_lease()
            .await
            .ok_or(UpdateContextError::SessionClosing)?;
        let runtime = self.runtime();
        runtime
            .lock()
            .await
            .context_manager
            .lock()
            .await
            .set_user_context(ctx);
        Ok(())
    }

    /// 消息投影（session.get RPC 用）：从主 agent 的消息窗口取
    pub async fn messages(&self) -> Vec<Message> {
        let runtime = self.runtime();
        let cm = runtime.lock().await.context_manager.clone();
        cm.lock().await.message_view()
    }

    pub async fn queued_inputs(&self) -> Vec<QueuedInput> {
        let runtime = self.runtime();
        let rt = runtime.lock().await;
        rt.pending
            .iter()
            .map(|p| QueuedInput {
                id: p.id.clone(),
                text: p.message.text_content().unwrap_or_default().to_string(),
                timing: match p.timing {
                    crate::agent::runtime::DeliveryTiming::NextStep => "next_step".into(),
                    crate::agent::runtime::DeliveryTiming::NextTurn => "next_turn".into(),
                },
            })
            .collect()
    }

    /// 完整会话快照：Session 元数据 + 主 Agent 的原子快照。
    pub async fn snapshot(&self) -> Result<SessionSnapshot, SnapshotError> {
        let main_agent = self.agent_snapshot(MAIN_ACTOR, None, 100).await?;
        Ok(SessionSnapshot {
            session_id: self.id.clone(),
            workspace: self.workspace.clone(),
            roster: self.roster().await,
            queued_inputs: self.queued_inputs().await,
            apps_generation: self.deps.tools.generation(),
            main_agent,
        })
    }

    /// Session 元数据订阅的当前投影。
    pub async fn metadata(&self) -> wem_protocol::session::SessionMetadataNotification {
        wem_protocol::session::SessionMetadataNotification {
            session_id: self.id.clone(),
            roster: self.roster().await,
            queued_inputs: self.queued_inputs().await,
            apps_generation: self.deps.tools.generation(),
        }
    }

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

    async fn work_lease(&self) -> Option<WorkLease> {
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

    /// 会话权限快照（/permissions 命令用）：规则（deny 组在前、组内按来源
    /// 优先级）+ 免打扰开关
    pub async fn list_permissions(&self) -> wem_protocol::permission::PermissionSnapshot {
        let runtime = self.runtime();
        let permission = runtime.lock().await.permission.clone();
        permission.lock().await.snapshot()
    }

    /// 切换模型。agent_id 缺省（或 main）= 主 agent；其余按现有寻址规则
    ///（id 或派发时给的名字）解析成子 agent 成员。
    ///
    /// 生效时机是下一轮：每轮开头的 resolve_turn_model 重新读 config，本轮
    /// 已冻结的模型与窗口不变——所以这里既不打断运行中的一轮，也不为它失败
    /// 回滚。成功后推一次元数据，roster 里的 model 随之更新（界面芯片跟上）
    pub async fn set_agent_model(
        &self,
        agent_id: Option<&str>,
        model: String,
    ) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能切换模型".to_string())?;
        let target = match agent_id.map(str::trim).filter(|id| !id.is_empty()) {
            None => MAIN_ACTOR.to_string(),
            Some(needle) => self
                .resolve_agent(needle)
                .await
                .ok_or_else(|| format!("agent {needle} 不存在"))?,
        };
        let model = self.registered_model(model)?;
        if target == MAIN_ACTOR {
            self.set_main_model(model).await?;
        } else {
            self.set_sub_model(&target, model).await?;
        }
        self.signal_metadata();
        Ok(())
    }

    /// 模型名的唯一入口校验：空串落全局默认，未注册当场拒绝（配置里留一个
    /// 路由不了的名字，之后每轮都只是「模型未注册」的失败轮）
    fn registered_model(&self, model: String) -> Result<String, String> {
        let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
        let model = if model.is_empty() {
            registry.default_model().to_string()
        } else {
            model
        };
        if registry.resolve(&model).is_none() {
            return Err(format!("模型 '{model}' 未注册（无对应 provider 端点）"));
        }
        Ok(model)
    }

    async fn set_main_model(&self, model: String) -> Result<(), String> {
        let runtime = self.runtime();
        let (old_config, new_config) = {
            let mut rt = runtime.lock().await;
            let old_config = rt.config.clone();
            rt.config.model = model;
            (old_config, rt.config.clone())
        };
        if let Err(error) = self.persist_main_config(&new_config) {
            runtime.lock().await.config = old_config;
            return Err(error);
        }
        Ok(())
    }

    /// 子 agent 的模型切换：有运行时改内存配置并落库（失败回滚）；休眠成员
    ///（runtime 已销毁）直接写库，唤醒时按库里那份配置重建运行时
    async fn set_sub_model(&self, agent_id: &str, model: String) -> Result<(), String> {
        let entry = self
            .sub_agents
            .get(agent_id)
            .map(|entry| entry.value().clone())
            .ok_or_else(|| format!("agent {agent_id} 不存在"))?;
        let runtime = entry.lock().await.runtime.clone();
        match runtime {
            // 锁纪律（同 set_app_enabled）：rt 锁只包住「读旧值 + 写新值」，
            // 落库在锁外——持久层 IO 不占运行时锁，失败再取锁回滚
            Some(runtime) => {
                let (old_config, new_config) = {
                    let mut rt = runtime.lock().await;
                    let old_config = rt.config.clone();
                    rt.config.model = model;
                    (old_config, rt.config.clone())
                };
                if let Err(error) = self.persist_agent_config(agent_id, &new_config) {
                    runtime.lock().await.config = old_config;
                    return Err(error);
                }
                Ok(())
            }
            // 休眠：库里那份配置就是它的全部状态，写进去即等于换了模型
            None => {
                let Some(db) = self.deps.db.as_ref() else {
                    return Err(format!("agent {agent_id} 已休眠，且无持久层可写入模型"));
                };
                let mut config = crate::repo::agent_repo::get_config(db, agent_id)
                    .ok_or_else(|| format!("agent {agent_id} 缺少登记配置"))?;
                config.model = model;
                crate::repo::agent_repo::set_config(db, agent_id, &config)
            }
        }
    }

    /// 会话级思考档位（变更入流，重启后保持）
    pub async fn set_thinking(&self, thinking: Option<String>) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能切换思考档位".to_string())?;
        let runtime = self.runtime();
        let (old_config, new_config) = {
            let mut rt = runtime.lock().await;
            let old_config = rt.config.clone();
            rt.config.thinking = thinking;
            (old_config, rt.config.clone())
        };
        if let Err(error) = self.persist_main_config(&new_config) {
            runtime.lock().await.config = old_config;
            return Err(error);
        }
        Ok(())
    }

    /// 启用或禁用当前 Agent 的可选 App。配置立即写入 Runtime 与 agents 表，
    /// 但本 Step 已冻结的 ToolSet 不变，下一个 Step 重新解析。
    pub async fn set_app_enabled(
        &self,
        agent_id: &str,
        app_id: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能调整 App".to_string())?;
        let runtime = if agent_id == MAIN_ACTOR {
            self.runtime()
        } else {
            let entry = self
                .sub_agents
                .get(agent_id)
                .map(|entry| entry.value().clone())
                .ok_or_else(|| format!("agent {agent_id} 不存在"))?;
            entry
                .lock()
                .await
                .runtime
                .clone()
                .ok_or_else(|| format!("agent {agent_id} 当前没有运行时"))?
        };

        if crate::agent::tools::is_core_app(app_id) {
            return Err(format!("App {app_id} 是核心能力，不能禁用"));
        }

        // 锁纪律（同 agent_snapshot / clear_conversation）：rt 锁内只取快照，
        // cm 锁单独拿——压缩在 cm 锁内跨网络 await（最长 120s），嵌套持 rt 锁
        // 等 cm 会把 deliver / abort / 通知注入一起拖住
        let (role, old_config, context_manager) = {
            let rt = runtime.lock().await;
            let role = match rt.kind {
                AgentKind::Main => ToolRole::Main,
                AgentKind::Sub => ToolRole::SubAgent,
            };
            (role, rt.config.clone(), rt.context_manager.clone())
        };
        let mut new_config = old_config.clone();
        new_config.enabled_apps.retain(|current| current != app_id);
        if enabled {
            new_config.enabled_apps.push(app_id.to_string());
        }
        // 两份 schema 预算一把 cm 锁内取齐：policy_for 只读配置，这里不假设
        // enabled_apps 与预算无关，新旧各算一次
        let (old_budget, new_budget) = {
            let cm = context_manager.lock().await;
            (
                cm.policy_for(&old_config).tool_schema_budget,
                cm.policy_for(&new_config).tool_schema_budget,
            )
        };

        // surface 解析与校验都在锁外
        let current_surface = crate::agent::tools::AgentToolSet::resolve(
            &self.deps.tools,
            role,
            &old_config.allowed_tools,
            &old_config.enabled_apps,
            old_budget,
        );
        if !current_surface.discoverable_app_ids().contains(app_id) {
            return Err(format!(
                "App {app_id} 对当前 Agent 不可见，或已被工具白名单排除"
            ));
        }
        if !enabled && !old_config.allowed_tools.is_empty() {
            return Err(format!(
                "App {app_id} 由 allowed_tools 显式启用；调整工具白名单后才会移除"
            ));
        }

        let next_surface = crate::agent::tools::AgentToolSet::resolve(
            &self.deps.tools,
            role,
            &new_config.allowed_tools,
            &new_config.enabled_apps,
            new_budget,
        );
        if enabled
            && next_surface
                .deferred_app_ids()
                .iter()
                .any(|id| id == app_id)
        {
            return Err(format!(
                "启用 App {app_id} 会超过工具 schema 预算；请先禁用其他可选 App"
            ));
        }

        // 重取 rt 锁提交：期间配置被并发改动（set_model / set_thinking 等）
        // 就放弃本次而不是覆盖，调用方带新状态重算
        let mut rt = runtime.lock().await;
        if rt.config != old_config {
            return Err("配置已并发变更，请重试".to_string());
        }
        self.persist_agent_config(agent_id, &new_config)?;
        rt.config = new_config;
        Ok(())
    }

    fn persist_main_config(&self, config: &AgentConfig) -> Result<(), String> {
        let Some(db) = self.deps.db.as_ref() else {
            return Ok(());
        };
        crate::repo::agent_repo::set_config(db, &main_agent_key(&self.id), config)
    }

    fn persist_agent_config(&self, agent_id: &str, config: &AgentConfig) -> Result<(), String> {
        let Some(db) = self.deps.db.as_ref() else {
            return Ok(());
        };
        let key = if agent_id == MAIN_ACTOR {
            main_agent_key(&self.id)
        } else {
            agent_id.to_string()
        };
        crate::repo::agent_repo::set_config(db, &key, config)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task_notifications_cancel.cancel();
    }
}

/// request_id 归一化：空串视为 None（旧协议 / 内存直连不带 id）
fn normalize_request_id(request_id: Option<String>) -> Option<String> {
    request_id.filter(|id| !id.is_empty())
}
