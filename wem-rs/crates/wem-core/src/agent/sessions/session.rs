//! Session — 会话（运行期对象）：一个会话在内存里的自足代表
//!
//! 会话边界模型：会话是一段对话的归属边界，名下成员——一个主 agent（id 恒为 "main"）+
//! 若干子 agent——平铺在成员登记表里。组织归会话：查全景、找审批挂起者、
//! 空闲扫描、销毁取消，全部直接读写成员表，不经过主 agent。
//! AgentRuntime 是纯执行实体（见 runtime/agent.rs），不管组织。
//!
//! 本文件是 Session 概念的全部：定义 + AgentEntry（成员表的行）+ 按分栏
//! 组织的全部方法（基础 / 执行 / 查询设置 / 子 agent 池）。
//! 对外接口的数据形状（错误类型等）在 types.rs；数据侧在 agent_event_logs /
//! agents 和 sessions 表；集合与生命周期在 manager.rs。

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{Mutex, RwLock, broadcast};

use wem_protocol::event::{AgentEvent, AgentLifecycle, RunState};
use wem_protocol::message::Message;
use wem_protocol::permission::{ApprovalDecision, PermissionRule};
use wem_protocol::session::{
    AgentConfig, AgentKind, MessageSource, QueuedInput, RewindPoint, RewindPointKind,
    SessionContent, SessionView, UserContext, main_agent_key,
};

use crate::agent::runtime::loop_runner::PersistFn;
use crate::agent::runtime::{
    AgentRuntime, Delivered, Delivery, DoneCallback, ExecutionResources, RunCompletion, RunHandle,
    WorkLease,
};

use super::events::{HistoryEvent, MAIN_ACTOR};
use super::session_deps::SessionDeps;
use super::types::{
    ResolvePermissionError, ResolveQuestionError, StartChatError, UpdateContextError,
};
use super::{RosterEntry, SessionRoster};

/// 成员登记表的一行。子 agent 池语义：持久执行体，待机 / 运行 / 休眠三态。
/// 真休眠 = runtime 对象销毁（None），状态留在 agents 与对话日志；
/// 唤醒时从流重放重新实例化
pub(crate) struct AgentEntry {
    /// 休眠时为 None（runtime 已销毁，唤醒时从流重放重建）；
    /// 主 agent 恒为 Some（主 agent 不休眠）
    pub runtime: Option<Arc<Mutex<AgentRuntime>>>,
    /// 主 agent 派发时给的展示名字（可用于寻址；空 = 无名，主 agent 恒空）
    pub name: String,
    /// 任务摘要（list_agents / roster 展示）
    pub summary: String,
    /// 收尾守卫标记：执行正常跑完时仍是 Active，等收尾闭包处理；
    /// 被取消 / 中止时提前改掉，收尾闭包见非 Active 跳过。
    ///（与 runtime.state 是两个东西——那是执行状态机，这是外部干预标记）
    pub status: AgentLifecycle,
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
    status: AgentLifecycle,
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
    /// 主 Agent 的持久日志键。对外逻辑 id 仍是 main；日志键必须全局唯一。
    pub(crate) main_agent_id: String,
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
    event_tx: broadcast::Sender<AgentEvent>,
    /// 执行上下文：装配时注入的外部资源，之后不再回调 SessionManager
    pub(crate) deps: SessionDeps,
}

/// 连续唤醒预算默认值（用户输入时重置——用户重新参与就是新一轮对话）
const WAKE_BUDGET_DEFAULT: usize = 3;

impl Session {
    // ─── 构造与基础 ──────────────────────────────────────────

    /// 装配（SessionManager 的 create/load 调用；字段一次到位，
    /// 主 agent 随构造入表——Session 建好即含完整成员）
    pub(crate) fn new(
        id: String,
        workspace: Option<String>,
        session_cancel: tokio_util::sync::CancellationToken,
        main_runtime: Arc<Mutex<AgentRuntime>>,
        event_tx: broadcast::Sender<AgentEvent>,
        execution: Arc<ExecutionResources>,
        deps: SessionDeps,
    ) -> Self {
        let main_agent_id = main_agent_key(&id);
        let main_agent = AgentEntry {
            runtime: Some(main_runtime),
            name: String::new(),
            summary: String::new(),
            status: AgentLifecycle::Idle,
            last_active: std::time::Instant::now(),
            run: None,
            transition: None,
        };
        Self {
            id,
            main_agent_id,
            workspace,
            session_cancel,
            execution,
            task_notifications_cancel: tokio_util::sync::CancellationToken::new(),
            main_agent,
            sub_agents: Arc::new(DashMap::new()),
            sub_pool_lock: Arc::new(Mutex::new(())),
            event_tx,
            deps,
            wake_budget: std::sync::atomic::AtomicUsize::new(WAKE_BUDGET_DEFAULT),
            lifecycle: Arc::new(RwLock::new(())),
            active_work: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            closing: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 消费本会话任务总线上的完成通知，注入所属 Agent。
    /// Session 卸载或销毁时由取消令牌结束，不依赖其他会话。
    pub(crate) fn start_task_notifications(self: &Arc<Self>) {
        let tasks = self.execution.tasks.clone();
        let cancel = self.task_notifications_cancel.clone();
        let session = Arc::downgrade(self);
        tokio::spawn(async move {
            let Some(mut notices) = tasks.take_receiver().await else {
                return;
            };
            loop {
                let notice = tokio::select! {
                    _ = cancel.cancelled() => break,
                    notice = notices.recv() => match notice {
                        Some(notice) => notice,
                        None => break,
                    },
                };
                let Some(session) = session.upgrade() else {
                    break;
                };
                let _ = session.event_tx.send(AgentEvent::SystemNotice {
                    text: notice.text.clone(),
                });
                if let Err(error) = session
                    .inject_notice(
                        notice.target_agent_id.as_deref(),
                        &notice.text,
                        notice.source,
                        notice.scheduled,
                    )
                    .await
                {
                    tracing::warn!(
                        session = %session.id,
                        %error,
                        "任务通知投递失败"
                    );
                }
            }
        });
    }

    pub(crate) fn stop_task_notifications(&self) {
        self.task_notifications_cancel.cancel();
    }

    /// 主 agent 运行时句柄（调用方自己 lock）。主 agent 恒在表里（构造
    /// 插入、无删除路径），expect 只在内存被破坏时触发
    pub fn runtime(&self) -> Arc<Mutex<AgentRuntime>> {
        self.main_agent
            .runtime
            .clone()
            .expect("主 agent 恒有运行时")
    }

    /// 本会话的对话日志。
    pub(crate) fn agent_event_log(&self) -> super::agent_event_log::AgentEventLog {
        self.deps
            .main_agent_event_log(&self.main_agent_id, &self.id)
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
                status: entry.status,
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
    pub fn event_sender(&self) -> broadcast::Sender<AgentEvent> {
        self.event_tx.clone()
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
        let main_status = {
            let rt = main_runtime.lock().await;
            format!("{:?}", rt.state).to_lowercase()
        };
        let mut sub_agents = Vec::new();
        for m in snapshot {
            // 休眠成员（runtime 已销毁）状态由 None 直接表达，不占锁
            let status = match m.transition {
                Some(AgentTransition::Cancel) => "cancelling".to_string(),
                Some(AgentTransition::Release) => "releasing".to_string(),
                None if m.runtime.is_none() => "hibernated".to_string(),
                None => {
                    let s = format!(
                        "{:?}",
                        m.runtime.expect("runtime checked").lock().await.state
                    );
                    s.to_lowercase()
                }
            };
            sub_agents.push(RosterEntry {
                id: m.id.clone(),
                agent_id: Some(m.id),
                name: m.name,
                summary: m.summary,
                status,
            });
        }
        SessionRoster {
            main_agent: RosterEntry {
                id: MAIN_ACTOR.to_string(),
                agent_id: Some(MAIN_ACTOR.to_string()),
                name: String::new(),
                summary: main_status.clone(),
                status: main_status,
            },
            sub_agents,
            tasks: self
                .execution
                .tasks
                .list_active()
                .into_iter()
                .filter(|r| !r.kind.is_sub_agent())
                .map(|r| RosterEntry {
                    status: r.status.label(),
                    id: r.id.clone(),
                    agent_id: Some(r.agent_id.clone()),
                    name: String::new(),
                    summary: format!("[{}] {}", r.kind.label(), r.summary),
                })
                .collect(),
        }
    }

    // ─── 执行（起一轮 / 打断 / 审批 / 压缩 / 后台回流）────────

    /// 启动一轮对话。事件不随返回值交给调用方——所有会话的 AgentEvent 经
    /// 全局汇聚通道广播（subscribe_all_events），daemon 每连接一个转发任务
    /// 推给客户端，与发起连接解耦。
    /// 门检在锁内原子完成：忙拒绝 / 幂等重试放行 / 空闲置 Running + 换令牌
    /// 起一轮对话。空闲 → 直接开工；忙（Running/WaitingApproval）→ 按
    /// delivery 入队等待消费（02 末节：SessionBusy 只留给会话已销毁场景）。
    /// delivery 缺省 followUp（干完手头的再接）；steer = 下一个 step 生效
    pub async fn start_chat(
        &self,
        user_msg: String,
        request_id: Option<String>,
        delivery: Option<wem_protocol::session::DeliveryMode>,
        attachments: Vec<String>,
    ) -> Result<(), StartChatError> {
        use wem_protocol::session::DeliveryMode;
        let run_lease = self.work_lease().await.ok_or(StartChatError::SessionBusy)?;
        let runtime = self.runtime();
        // 先构造完整消息（文本 + 物化附件；含文件 IO，锁外做一次，
        // 忙时入队与闲时直发共用）。文本空且无有效附件 = 无事发生
        let Some(message) = self.build_user_message(user_msg, &attachments).await else {
            return Ok(());
        };
        let normalized_request_id = normalize_request_id(request_id);
        // 幂等判定（只用户消息带 request_id）：已处理过 → 拒绝重复；
        // 正在处理的同一条重试 → 放行（事件经全局通道广播，重试方订阅即可收到）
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
                mode,
                request_id: normalized_request_id,
                on_done: None,
                run_lease: Some(run_lease),
                wake: true,
            },
        )
        .await;
        if let Ok(Delivered::Queued(position)) = outcome {
            let hint = match mode {
                DeliveryMode::Steer => "下一轮执行前生效",
                DeliveryMode::FollowUp => "本任务结束后接续",
            };
            let _ = self.event_tx.send(AgentEvent::SystemNotice {
                text: format!("已排队：第 {position} 位（{hint}）"),
            });
        }
        outcome.map_err(StartChatError::EventLog)?;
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
        let input = self
            .runtime()
            .lock()
            .await
            .dequeue(id)
            .ok_or_else(|| "排队条目不存在（可能已被消费）".to_string())?;
        let text = input.message.text_content().unwrap_or_default().to_string();
        let persist: PersistFn = self
            .deps
            .main_persist_fn(self.main_agent_id.clone(), self.id.clone());
        persist(HistoryEvent::InputClaimed {
            ids: vec![id.to_string()],
        })?;
        let _ = self
            .event_tx
            .send(AgentEvent::InputClaimed { id: id.to_string() });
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
        (!content.is_empty()).then_some(Message {
            source: MessageSource::User,
            content,
        })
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
        let cleared = {
            let mut rt = runtime.lock().await;
            rt.cancel.cancel();
            // abort 语义：清「并入当前轮」的（过时的即时纠正没有意义），
            // 留「等本轮结束」的（下次显式 send 时按序消费，不自动续跑）
            rt.clear_next_step()
        };
        // 被清的条目逐条销账 + 广播：不销的话账本里仍是「已入队未投递」，
        // 重启装载时会被重投——被主动丢弃的消息就复活了；不广播则
        // 客户端的排队条永远挂着
        let persist: PersistFn = self
            .deps
            .main_persist_fn(self.main_agent_id.clone(), self.id.clone());
        for id in cleared {
            persist(HistoryEvent::InputClaimed {
                ids: vec![id.clone()],
            })?;
            let _ = self.event_tx.send(AgentEvent::InputClaimed { id });
        }
        Ok(())
    }

    /// 会话内历史检索（/search；AgentEventLog::search 的实现接线到此）。
    /// 返回命中的消息文本（按流序，最多 limit 条）
    pub fn search_history(&self, query: &str, limit: usize) -> Vec<String> {
        self.agent_event_log()
            .search(query, limit)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|m| m.text_content().map(|t| t.to_string()))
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
        let mut candidates = self.agent_event_log().rewind_candidates()?;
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
            if out.len() >= 200 {
                break;
            }
        }
        // 目录在前，同组按名排序（与桌面端一致——候选列表可预期）
        out.sort_by(|a, b| {
            b.is_directory
                .cmp(&a.is_directory)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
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
    ) -> Result<String, String> {
        let row = self
            .execution
            .tasks
            .find(task_id)
            .ok_or_else(|| format!("任务不存在：{task_id}"))?;
        match &row.output {
            Some(src) => Ok(src.read(offset).await),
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
        let msg = Message {
            source: MessageSource::System,
            content: vec![wem_protocol::message::ContentBlock::Text {
                text: notice.clone(),
            }],
        };
        self.agent_event_log()
            .append(&HistoryEvent::message(msg.clone()))?;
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
        if rt.state != RunState::Idle {
            return Err(format!(
                "会话正在运行（{:?}），先等这轮结束再回退",
                rt.state
            ));
        }
        if !rt.pending.is_empty() {
            return Err("还有排队中的输入，先处理或撤回再回退".to_string());
        }
        if rt.pending_approval.is_some() || rt.pending_question.is_some() {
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
        if self
            .sub_snapshots()
            .await
            .iter()
            .any(|entry| entry.status != AgentLifecycle::Released)
        {
            return Err("还有未释放子 agent，先释放后再回退".to_string());
        }

        let history = self.agent_event_log();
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
        let projected = history.derive_messages_up_to(target_seq)?;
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
        let notice = Message {
            source: MessageSource::System,
            content: vec![wem_protocol::message::ContentBlock::Text {
                text: if restored_files == 0 {
                    "对话已回退到指定位置，后续内容不再作为上下文。".to_string()
                } else {
                    format!(
                        "对话已回退到指定位置，并恢复 {restored_files} 个文件；后续内容不再作为上下文。"
                    )
                },
            }],
        };

        if let Err(error) = history.append_rewind(target_seq, snapshot_point, reason, &notice) {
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
        let new_view = history.derive_messages()?;
        let mut cm = rt.context_manager.lock().await;
        cm.clear_conversation();
        cm.set_window(new_view);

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
            let matched = rt
                .pending_approval
                .as_ref()
                .is_some_and(|pending| pending.approval_id == approval_id);
            if matched {
                let pending = rt
                    .pending_approval
                    .take()
                    .expect("matched pending approval must exist");
                if rt.state == RunState::WaitingApproval {
                    rt.set_state(RunState::Running);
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
            let matched = rt
                .pending_approval
                .as_ref()
                .is_some_and(|pending| pending.approval_id == approval_id);
            if !matched {
                continue;
            }
            let pending = rt
                .pending_approval
                .take()
                .expect("matched pending approval must exist");
            if rt.state == RunState::WaitingApproval {
                rt.set_state(RunState::Running);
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
            let p = rt
                .pending_question
                .take()
                .ok_or(ResolveQuestionError::NoPendingQuestion)?;
            if rt.state == RunState::WaitingApproval {
                rt.set_state(RunState::Running);
            }
            p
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
            if rt.state != RunState::Idle || !rt.pending.is_empty() {
                return Err("会话空闲且没有排队输入后才能压缩".to_string());
            }
            // 占位（不发事件）：压缩期间 start_chat 因 Running 拒绝新执行
            rt.set_state(RunState::Running);
            rt.context_manager.clone()
        };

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
            .main_persist_fn(self.main_agent_id.clone(), self.id.clone());
        let result = match route {
            Ok((_model, provider)) => cm.lock().await.compact(provider.as_ref(), &persist).await,
            Err(e) => Err(e),
        };
        // 恢复空闲（成功失败都恢复——占位只为了压缩期间的互斥）
        runtime.lock().await.set_state(RunState::Idle);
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
            if rt.state != RunState::Idle || !rt.pending.is_empty() {
                return Err("会话空闲且没有排队输入后才能清空".to_string());
            }
            let cm = rt.context_manager.clone();
            self.agent_event_log()
                .append(&HistoryEvent::ConversationCleared)?;
            cm.lock().await.clear_conversation();
        }
        Ok(())
    }

    /// 注入消息到主 agent 上下文并按需启动执行——所有非用户输入的
    /// 统一入口（通知监听 / 子 agent 落定汇报）。
    /// 忙（Running/WaitingApproval）：通知入队（上下文尾部可能有未闭合的
    /// tool_use，直接 append 会破坏配对相邻性），下一个 step 边界排干。
    /// 空闲：注入 + 起新执行。scheduled = 约定型触发（定时器），不受
    /// 连续唤醒预算管；自发型（任务完成）预算只数它
    pub async fn inject_and_start(
        &self,
        text: &str,
        source: MessageSource,
        scheduled: bool,
    ) -> Result<(), String> {
        use wem_protocol::session::DeliveryMode;
        let run_lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能投递通知".to_string())?;
        let runtime = self.runtime();
        // 唤醒预算：空闲时自发型通知连续唤醒到次数即停——防自激循环
        //（01 阶段七 dsh 的教训）。预算耗尽仍要投递（内容不丢），只是不再
        // 起新轮，等下次有人带动；约定型（scheduled）是设定时的承诺，不进预算
        let wake = scheduled
            || self
                .wake_budget
                .fetch_update(
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                    |b| (b > 0).then_some(b - 1),
                )
                .is_ok();
        if !wake {
            tracing::info!("连续唤醒预算用完，通知只入队、不唤醒");
        }

        let mut msg = Message::user(text.to_string());
        msg.source = source;
        AgentRuntime::deliver(
            &runtime,
            &self.id,
            Delivery {
                message: msg,
                mode: DeliveryMode::FollowUp,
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
    pub async fn inject_notice(
        self: &Arc<Self>,
        target_agent_id: Option<&str>,
        text: &str,
        source: MessageSource,
        scheduled: bool,
    ) -> Result<(), String> {
        match target_agent_id.unwrap_or(MAIN_ACTOR) {
            MAIN_ACTOR => self.inject_and_start(text, source, scheduled).await,
            target => self.deliver_to_sub_agent(target, text, source).await,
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
        cm.lock().await.window_messages()
    }

    /// 主 agent 当前配置快照（session.get 恢复用）：与 agents.config 一致，
    /// 让客户端恢复会话后知道「这个会话在用什么模型」而不是全局默认
    pub async fn config(&self) -> wem_protocol::session::AgentConfig {
        self.runtime().lock().await.config.clone()
    }

    /// 完整读模型：内容 + 成员 + 队列 + 等待用户处理的交互。
    pub async fn view(&self) -> SessionView {
        let content = SessionContent {
            messages: self.messages().await,
            config: self.config().await,
        };
        let (queued_inputs, pending_approval, pending_question) = {
            let runtime = self.runtime();
            let rt = runtime.lock().await;
            let queued = rt
                .pending
                .iter()
                .map(|p| QueuedInput {
                    id: p.id.clone(),
                    text: p.message.text_content().unwrap_or_default().to_string(),
                    timing: match p.timing {
                        crate::agent::runtime::DeliveryTiming::NextStep => "next_step".into(),
                        crate::agent::runtime::DeliveryTiming::NextTurn => "next_turn".into(),
                    },
                })
                .collect();
            (
                queued,
                rt.pending_approval.is_some(),
                rt.pending_question.is_some(),
            )
        };
        SessionView {
            session_id: self.id.clone(),
            content,
            roster: self.roster().await,
            queued_inputs,
            pending_approval,
            pending_question,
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
            if rt.state != RunState::Idle
                || !rt.pending.is_empty()
                || rt.pending_approval.is_some()
                || rt.pending_question.is_some()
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

    /// 会话权限规则快照（/permissions 命令用；deny 组在前、组内按来源优先级）
    pub async fn list_permissions(&self) -> Vec<PermissionRule> {
        let runtime = self.runtime();
        let permission = runtime.lock().await.permission.clone();
        permission.lock().await.list_rules()
    }

    pub async fn set_model(&self, model: String) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能切换模型".to_string())?;
        let runtime = self.runtime();
        let model = {
            let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
            let model = if model.is_empty() {
                registry.default_model().to_string()
            } else {
                model
            };
            if registry.resolve(&model).is_none() {
                return Err(format!("模型 '{model}' 未注册（无对应 provider 端点）"));
            }
            model
        };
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

    fn persist_main_config(&self, config: &AgentConfig) -> Result<(), String> {
        let Some(db) = self.deps.db.as_ref() else {
            return Ok(());
        };
        crate::repo::agent_repo::set_config(db, &self.main_agent_id, config)
    }

    // ─── 子 agent 池（出生 / 生命周期 / 通信 / 休眠 / 唤醒）──

    /// 派发一个子 agent（spawn_agent 工具的内部实现）。
    /// 异步：立即返回 agent_id，子 agent 的执行在后台跑。
    /// 任务指令作为初始上下文注入（source=User——对子 agent 来说主 agent 就是任务发起者）。
    /// name：主 agent 给的可读标签（展示 + 寻址）；空 = 无名。本会话内唯一
    pub async fn spawn_sub_agent(
        self: &Arc<Self>,
        task: &str,
        tools_override: Option<Vec<String>>,
        name: Option<String>,
    ) -> Result<String, String> {
        let work_lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能派发子 agent".to_string())?;
        let _pool = self.sub_pool_lock.clone().lock_owned().await;
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        // 名字：规范化后必须在本会话内唯一（寻址按名字唯一匹配的前提）
        let name = normalize_agent_name(name.as_deref());
        if self.execution.tasks.name_taken(&name) {
            return Err(format!(
                "名字「{name}」已被本会话另一个子 agent 占用，换一个"
            ));
        }
        let main_runtime = self.runtime();
        let mut config = main_runtime.lock().await.config.clone();
        // 池上限：待机 + 运行 + 休眠都占名额，到顶需先释放一个（鼓励主动释放）
        let max = *self
            .deps
            .max_sub_agents
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if self.sub_count() >= max {
            return Err(format!(
                "子 agent 池已满（{}/{}）：先释放一个不再需要的子 agent 再新建",
                self.sub_count(),
                max
            ));
        }
        // 工具配置只保存筛选策略。显式列表只能缩窄主 agent 的可用范围；
        // 缺省直接继承策略。子角色特有的排除项在每次 Step 组装时统一应用。
        let inherited = config.allowed_tools.clone();
        config.allowed_tools = match tools_override.filter(|tools| !tools.is_empty()) {
            None => inherited,
            Some(requested) if inherited.is_empty() => requested,
            Some(requested) => {
                let narrowed: Vec<String> = inherited
                    .iter()
                    .filter(|name| requested.iter().any(|item| item == *name))
                    .cloned()
                    .collect();
                if narrowed.is_empty() {
                    return Err("子 agent 的工具列表与主 agent 的可用范围没有交集".to_string());
                }
                narrowed
            }
        };
        // 专用 system prompt：身份段写明子 agent 职责，工具/环境段组装时自动追加
        config.system_prompt_override = Some(crate::agent::context::sub_agent_identity_section(
            MAIN_ACTOR, task,
        ));

        let initial_message = Message::user(task.to_string());
        let initial_context = vec![initial_message.clone()];
        let runtime = Arc::new(Mutex::new(
            self.build_sub_runtime(agent_id.clone(), config.clone(), initial_context)
                .await,
        ));
        let prepared_run = AgentRuntime::prepare_run(
            runtime.clone(),
            self.id.clone(),
            None,
            Some(self.sub_done_callback(&agent_id)),
            Some(work_lease),
        )
        .await;

        // 登记：成员表 + agents 表
        let summary = crate::util::truncate_chars(task.trim(), 80);
        if let Some(db) = self.deps.db.as_ref() {
            crate::repo::agent_repo::start_sub_agent(
                db,
                crate::repo::agent_repo::SubAgentStart {
                    id: &agent_id,
                    origin_session: &self.id,
                    name: &name,
                    summary: &summary,
                    config: &config,
                    initial_messages: std::slice::from_ref(&initial_message),
                    started_at: &crate::util::now_iso(),
                },
            )?;
        }

        let (start_tx, start_rx) = tokio::sync::oneshot::channel();
        let run = prepared_run.spawn_after(start_rx);
        self.sub_agents.insert(
            agent_id.clone(),
            Arc::new(Mutex::new(AgentEntry {
                runtime: Some(runtime.clone()),
                name: name.clone(),
                summary,
                status: AgentLifecycle::Active,
                last_active: std::time::Instant::now(),
                run: Some(run),
                transition: None,
            })),
        );
        // 统一任务表登记（规格与唤醒补登记共用一份）
        self.execution
            .tasks
            .clone()
            .spawn_with_id(&agent_id, self.sub_task_spawn(&agent_id, task, &name));
        let _ = start_tx.send(());
        Ok(agent_id)
    }

    /// 构造子 agent 的 runtime（spawn 出生 / 唤醒重建共用）：
    /// 自建事件通道（转发任务带 agent_id 汇入全局）+ 子流 persist
    async fn build_sub_runtime(
        &self,
        agent_id: String,
        config: AgentConfig,
        initial_context: Vec<Message>,
    ) -> AgentRuntime {
        let (sub_tx, _) = broadcast::channel(256);
        self.deps
            .forward_events(&self.id, Some(agent_id.clone()), &sub_tx);
        let deps = self.deps.runtime_deps(
            sub_tx,
            self.deps.sub_persist_fn(agent_id.clone()),
            self.execution.clone(),
        );
        let mut sub = AgentRuntime::new_sub(
            agent_id,
            MAIN_ACTOR.to_string(),
            config,
            &self.deps.global_policy,
            initial_context,
            self.session_cancel.clone(),
            deps,
        );
        // 权限继承：运行时规则（审批沉淀）随主 agent 走，子 agent 与主共用同一引擎
        sub.permission = self.runtime().lock().await.permission.clone();
        sub
    }

    /// 给子 agent 起一个执行（spawn 出生 / 派活 / 唤醒后复用）。
    /// 跑完统一走 complete_sub_agent 回待机
    /// 子 agent 一轮跑完的回调：回待机（Idle），不落定
    fn sub_done_callback(self: &Arc<Self>, agent_id: &str) -> DoneCallback {
        let session = self.clone();
        let agent_id = agent_id.to_string();
        Arc::new(move |completion| {
            let session = session.clone();
            let agent_id = agent_id.clone();
            Box::pin(async move { session.complete_sub_agent(&agent_id, completion).await })
        })
    }

    /// 子 agent 结束一轮任务：无论成功失败都回待机（Idle），池语义下子 agent
    /// 仍是可复用执行体；但任务登记和发给主 agent 的通知必须保留退出结果。
    /// 失败绝不能伪装成“完成”。
    /// 守卫：状态已非 Active（被取消 / 释放处理）就跳过，不覆盖
    pub async fn complete_sub_agent(self: &Arc<Self>, agent_id: &str, completion: RunCompletion) {
        let Some(entry) = self
            .sub_agents
            .get(agent_id)
            .map(|entry| entry.value().clone())
        else {
            return;
        };
        let mut entry = entry.lock().await;
        if entry.status != AgentLifecycle::Active
            || matches!(
                entry.transition,
                Some(AgentTransition::Cancel | AgentTransition::Release)
            )
        {
            return;
        }
        let Some(runtime) = entry.runtime.clone() else {
            return;
        };
        let result = completion.result;
        // 摘要 = 最后一条 assistant 文本的尾部（没有则提示无输出）
        let summary = {
            let cm = runtime.lock().await.context_manager.clone();
            let cm = cm.lock().await;
            cm.window()
                .iter()
                .rev()
                .find(|m| m.source == MessageSource::Assistant)
                .and_then(|m| m.text_content().map(str::to_string))
                .map(|t| crate::util::truncate_chars(t.trim(), 400))
                .unwrap_or_else(|| "(无文本输出)".into())
        };
        // 摘要读取有 await，之后重新取运行锁并校验代数。从这里到任务表、
        // 成员表、DB 落定期间运行锁不释放，新的投递无法插进半提交状态。
        let mut rt = runtime.lock().await;
        if rt.run_generation != completion.generation {
            return;
        }
        entry.status = AgentLifecycle::Idle;
        entry.last_active = std::time::Instant::now();
        entry.transition = None;
        // 执行收尾设了 Completed，这里覆盖回 Idle（子 agent 的常态是待机）
        rt.set_state(RunState::Idle);
        let outcome_summary = match &result {
            Ok(()) => summary.clone(),
            Err(reason) => {
                crate::util::truncate_chars(&format!("失败：{reason}\n{summary}"), 1_000)
            }
        };
        // 持久登记更新为待机（状态列随生命周期走，不再是终态）；失败原因
        // 同时留在 outcome_summary，重启后仍能区分“没输出”与“执行失败”。
        if let Some(db) = self.deps.db.as_ref() {
            crate::repo::agent_repo::update_status(db, agent_id, "idle", &outcome_summary);
        }
        let (task_status, notice) = match result {
            Ok(()) => (
                crate::agent::tasks::TaskStatus::Idle,
                format!(
                    "[sub agent {} 完成，转入待机] {summary}",
                    if entry.name.is_empty() {
                        agent_id.to_string()
                    } else {
                        format!("「{}」", entry.name)
                    }
                ),
            ),
            Err(reason) => (
                crate::agent::tasks::TaskStatus::Failed(
                    crate::agent::tasks::TaskFailureReason::sub_agent(format!(
                        "sub agent loop failed: {reason}"
                    )),
                ),
                format!(
                    "[sub agent {} 失败，转入待机] {reason}\n最近输出：{summary}",
                    if entry.name.is_empty() {
                        agent_id.to_string()
                    } else {
                        format!("「{}」", entry.name)
                    }
                ),
            ),
        };
        // 统一任务表：成功回 Idle；失败保留结构化 Failed，不能报成完成。
        self.execution.tasks.settle(agent_id, task_status);
        drop(rt);
        // 通知主 agent（走统一通知通道，来源保持 SubAgent 分账可见；
        // 细节用 task_output 读存档）
        self.execution.tasks.notify(crate::agent::tasks::Notice {
            target_agent_id: Some(MAIN_ACTOR.to_string()),
            text: notice,
            scheduled: false,
            source: MessageSource::SubAgent,
        });
    }

    /// 子 agent 接新活：登记行回到 Active、说明换成新任务
    /// （Idle → Active 的状态迁移，输出源不变）
    /// 再派活：登记行回 Active 并换说明。registry 是内存表（daemon 重启
    /// 即失）——行缺失（重启后唤醒重建的活体）则**补登记**：活着的执行体
    /// 绝不在册外（否则 task_list/task_output 全看不见它）
    fn rearm_sub_task(self: &Arc<Self>, agent_id: &str, task: &str, name: &str) {
        let registry = self.execution.tasks.clone();
        if registry.rearm(agent_id, crate::util::truncate_chars(task.trim(), 80)) {
            return;
        }
        // 行缺失（重启后唤醒重建的活体）：补登记——名字从成员表取，不丢标签
        registry
            .clone()
            .spawn_with_id(agent_id, self.sub_task_spawn(agent_id, task, name));
    }

    /// 子 agent 的登记规格（出生与唤醒补登记共用——一个实体一处定义）：
    /// id = agent_id；name = 展示标签；输出源 = 存档尾部；停止入口 = 打断当前轮保留实体
    pub(crate) fn sub_task_spawn(
        self: &Arc<Self>,
        agent_id: &str,
        task: &str,
        name: &str,
    ) -> crate::agent::tasks::TaskSpawn {
        let history = self.deps.agent_event_log(agent_id);
        crate::agent::tasks::TaskSpawn {
            agent_id: MAIN_ACTOR.to_string(),
            kind: crate::agent::tasks::TaskKind::sub_agent(),
            name: name.to_string(),
            summary: crate::util::truncate_chars(task.trim(), 80),
            progress: None,
            state_ref: None,
            stop: Some(std::sync::Arc::new(
                crate::agent::tasks::output_sources::SubAgentStop::new(self, agent_id.to_string()),
            )),
            output: Some(std::sync::Arc::new(move |_task_id: &str| {
                std::sync::Arc::new(crate::agent::tasks::output_sources::AgentLogSource::new(
                    history.clone(),
                ))
            })),
        }
    }

    /// 中止子 agent 当前任务（task_terminate 的内部实现）：先阻断新投递，
    /// 取消并等待当前 Run 退出，再回待机。agent_id 可传 id 或名字
    pub async fn cancel_sub_agent(self: &Arc<Self>, agent_id: &str) -> Result<(), String> {
        let session = self.clone();
        let needle = agent_id.to_string();
        tokio::spawn(async move { session.cancel_sub_agent_inner(&needle).await })
            .await
            .map_err(|error| format!("子 agent 取消任务异常退出: {error}"))?
    }

    async fn cancel_sub_agent_inner(self: &Arc<Self>, agent_id: &str) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭".to_string())?;
        let agent_id = self
            .resolve_agent(agent_id)
            .await
            .ok_or_else(|| format!("子 agent {agent_id} 不存在（传 id 或名字）"))?;
        let Some(entry) = self
            .sub_agents
            .get(&agent_id)
            .map(|entry| entry.value().clone())
        else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        let (runtime, run) = {
            let mut entry = entry.lock().await;
            if entry.transition == Some(AgentTransition::Release)
                || entry.status != AgentLifecycle::Active
            {
                return Ok(());
            }
            entry.transition = Some(AgentTransition::Cancel);
            (entry.runtime.clone(), entry.run.clone())
        };
        if let Some(rt) = runtime.as_ref() {
            rt.lock().await.cancel.cancel();
        }
        if let Some(run) = run {
            run.wait().await;
        }
        {
            let mut entry = entry.lock().await;
            if entry.transition != Some(AgentTransition::Cancel) {
                return Ok(());
            }
            entry.status = AgentLifecycle::Idle;
            entry.transition = None;
            entry.last_active = std::time::Instant::now();
            if let Some(db) = self.deps.db.as_ref() {
                crate::repo::agent_repo::update_status(db, &agent_id, "idle", "被主 agent 中止");
            }
            self.execution
                .tasks
                .settle(&agent_id, crate::agent::tasks::TaskStatus::Idle);
        }
        Ok(())
    }

    /// 释放子 agent：阻断新投递，取消并等待当前 Run，再销毁运行时、
    /// 移出成员表。日志保留为归档。agent_id 可传 id 或名字
    pub async fn release_sub_agent(self: &Arc<Self>, agent_id: &str) -> Result<(), String> {
        let session = self.clone();
        let needle = agent_id.to_string();
        tokio::spawn(async move { session.release_sub_agent_inner(&needle).await })
            .await
            .map_err(|error| format!("子 agent 释放任务异常退出: {error}"))?
    }

    async fn release_sub_agent_inner(self: &Arc<Self>, agent_id: &str) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭".to_string())?;
        let agent_id = self
            .resolve_agent(agent_id)
            .await
            .ok_or_else(|| format!("子 agent {agent_id} 不存在（传 id 或名字）"))?;
        let Some(entry) = self
            .sub_agents
            .get(&agent_id)
            .map(|entry| entry.value().clone())
        else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        let (summary, runtime, run) = {
            let mut entry = entry.lock().await;
            entry.transition = Some(AgentTransition::Release);
            (
                entry.summary.clone(),
                entry.runtime.clone(),
                entry.run.clone(),
            )
        };
        if let Some(rt) = runtime.as_ref() {
            rt.lock().await.cancel.cancel();
        }
        if let Some(run) = run {
            run.wait().await;
        }
        entry.lock().await.status = AgentLifecycle::Released;
        if let Some(db) = self.deps.db.as_ref() {
            crate::repo::agent_repo::release_agent(db, &agent_id, &summary)?;
        }
        let _pool = self.sub_pool_lock.lock().await;
        self.sub_agents.remove(&agent_id);
        self.execution
            .tasks
            .settle(&agent_id, crate::agent::tasks::TaskStatus::Cancelled);
        Ok(())
    }

    /// fork 当前主 agent 到后台（fork_current 工具）：克隆主 runtime 成子 agent
    /// （保留上下文与权限的运行时状态），主 agent 让出前台（cancel 当前执行回空闲）
    pub async fn fork_current(self: &Arc<Self>) -> Result<String, String> {
        let work_lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能 fork".to_string())?;
        let _pool = self.sub_pool_lock.clone().lock_owned().await;
        let main_runtime = self.runtime();
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        let max = *self
            .deps
            .max_sub_agents
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if self.sub_count() >= max {
            return Err(format!(
                "子 agent 池已满（{}/{}）：先释放一个再 fork",
                self.sub_count(),
                max
            ));
        }
        // 克隆主 runtime 状态，改身份成子 agent（id/parent/kind）。
        // 工具筛选策略原样继承，子角色排除项由 Step 组装统一应用。
        let mut cp = main_runtime.lock().await.checkpoint().await;
        cp.id = agent_id.clone();
        cp.parent = Some(MAIN_ACTOR.to_string());
        cp.kind = AgentKind::Sub;
        // 子 agent 的执行端与主分流：自己的事件通道 + 子流 persist
        let (sub_tx, _) = broadcast::channel(256);
        self.deps
            .forward_events(&self.id, Some(agent_id.clone()), &sub_tx);
        let deps = self.deps.runtime_deps(
            sub_tx,
            self.deps.sub_persist_fn(agent_id.clone()),
            self.execution.clone(),
        );
        let restored = AgentRuntime::from_checkpoint(cp.clone(), self.session_cancel.clone(), deps);
        let runtime = Arc::new(Mutex::new(restored));
        let prepared_run = AgentRuntime::prepare_run(
            runtime.clone(),
            self.id.clone(),
            None,
            Some(self.sub_done_callback(&agent_id)),
            Some(work_lease),
        )
        .await;

        let session = self.clone();
        tokio::spawn(async move {
            let _pool = _pool;
            if let Some(db) = session.deps.db.as_ref() {
                crate::repo::agent_repo::start_sub_agent(
                    db,
                    crate::repo::agent_repo::SubAgentStart {
                        id: &agent_id,
                        origin_session: &session.id,
                        name: "",
                        summary: "fork 自主 agent",
                        config: &cp.config,
                        initial_messages: &cp.context,
                        started_at: &crate::util::now_iso(),
                    },
                )?;
            }

            let (start_tx, start_rx) = tokio::sync::oneshot::channel();
            let run = prepared_run.spawn_after(start_rx);
            session.sub_agents.insert(
                agent_id.clone(),
                Arc::new(Mutex::new(AgentEntry {
                    runtime: Some(runtime.clone()),
                    name: String::new(),
                    summary: "fork 自主 agent".into(),
                    status: AgentLifecycle::Active,
                    last_active: std::time::Instant::now(),
                    run: Some(run),
                    transition: None,
                })),
            );
            {
                let history = session.deps.agent_event_log(&agent_id);
                session.execution.tasks.clone().spawn_with_id(
                    &agent_id,
                    crate::agent::tasks::TaskSpawn {
                        agent_id: MAIN_ACTOR.to_string(),
                        kind: crate::agent::tasks::TaskKind::sub_agent(),
                        name: String::new(),
                        summary: "fork 自主 agent".into(),
                        progress: None,
                        state_ref: None,
                        stop: Some(std::sync::Arc::new(
                            crate::agent::tasks::output_sources::SubAgentStop::new(
                                &session,
                                agent_id.clone(),
                            ),
                        )),
                        output: Some({
                            let history = history.clone();
                            std::sync::Arc::new(move |_task_id: &str| {
                                std::sync::Arc::new(
                                    crate::agent::tasks::output_sources::AgentLogSource::new(
                                        history.clone(),
                                    ),
                                )
                            })
                        }),
                    },
                );
            }
            let _ = start_tx.send(());
            main_runtime.lock().await.cancel.cancel();
            Ok(agent_id)
        })
        .await
        .map_err(|error| format!("fork 提交任务异常退出: {error}"))?
    }

    /// 空闲休眠扫描（单个会话）：Idle 且超过 timeout → 真休眠（销毁 runtime，
    /// 释放内存）。配置在 agents，对话在 agent_event_logs，唤醒时
    /// 从流重放。由 watchers 的定时循环调用
    pub async fn hibernate_idle_sub_agents(&self, timeout: std::time::Duration) {
        let Some(_lease) = self.work_lease().await else {
            return;
        };
        let candidates: Vec<(String, Arc<Mutex<AgentEntry>>)> = self
            .sub_agents
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
        for (key, entry) in candidates {
            let run = {
                let entry = entry.lock().await;
                if entry.status != AgentLifecycle::Idle
                    || entry.transition.is_some()
                    || entry.last_active.elapsed() < timeout
                {
                    continue;
                }
                entry.run.clone()
            };
            if let Some(run) = run {
                run.wait().await;
            }
            let mut entry = entry.lock().await;
            if entry.status != AgentLifecycle::Idle || entry.transition.is_some() {
                continue;
            }
            entry.status = AgentLifecycle::Hibernated;
            entry.runtime = None;
            entry.run = None;
            if let Some(db) = self.deps.db.as_ref() {
                crate::repo::agent_repo::update_status(db, &key, "hibernated", "");
            }
        }
    }

    /// 主 agent 给子 agent 派活 / 追加指令（send_to_sub_agent 主→子方向）。
    /// 透明处理三态：Active 追加指令、Idle 起执行派活、
    /// Hibernated 唤醒（从流重放重建 runtime）再派活。唤醒对上层透明
    pub async fn send_to_sub_agent(
        self: &Arc<Self>,
        agent_id: &str,
        text: &str,
    ) -> Result<(), String> {
        self.deliver_to_sub_agent(agent_id, text, MessageSource::User)
            .await
    }

    async fn deliver_to_sub_agent(
        self: &Arc<Self>,
        agent_id: &str,
        text: &str,
        source: MessageSource,
    ) -> Result<(), String> {
        let run_lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能投递子 agent".to_string())?;
        let agent_id = self
            .resolve_agent(agent_id)
            .await
            .ok_or_else(|| format!("子 agent {agent_id} 不存在（传 id 或名字）"))?;
        let entry = self
            .sub_agents
            .get(&agent_id)
            .map(|entry| entry.value().clone())
            .ok_or_else(|| format!("子 agent {agent_id} 不存在"))?;
        let mut entry = entry.lock().await;
        if entry.transition.is_some() {
            return Err(format!("子 agent {agent_id} 正在关闭或启动"));
        }
        let status = entry.status;
        let summary = entry.summary.clone();
        let name = entry.name.clone();
        use wem_protocol::session::DeliveryMode;
        // 统一入口投递：忙则入队等边界、空闲则起一轮。不再直插上下文——
        // 直插会落进「tool_use 已落、tool_result 未落」的执行窗口，撞散配对
        let on_done = Some(self.sub_done_callback(&agent_id));
        let mut msg = Message::user(text.to_string());
        msg.source = source;

        let outcome = match status {
            // 运行中 / 等审批：入队，下一个 step 边界生效（steer 语义）
            AgentLifecycle::Active => {
                let Some(runtime) = entry.runtime.clone() else {
                    return Err(format!("子 agent {agent_id} 状态异常"));
                };
                AgentRuntime::deliver(
                    &runtime,
                    &self.id,
                    Delivery {
                        message: msg,
                        mode: DeliveryMode::Steer,
                        request_id: None,
                        on_done,
                        run_lease: Some(run_lease),
                        wake: true,
                    },
                )
                .await?
            }
            AgentLifecycle::Idle => {
                let Some(runtime) = entry.runtime.clone() else {
                    return Err(format!("子 agent {agent_id} 状态异常"));
                };
                AgentRuntime::deliver(
                    &runtime,
                    &self.id,
                    Delivery {
                        message: msg,
                        mode: DeliveryMode::FollowUp,
                        request_id: None,
                        on_done,
                        run_lease: Some(run_lease),
                        wake: true,
                    },
                )
                .await?
            }
            // 休眠：唤醒——从 agents 恢复配置、重放对话日志恢复窗口，
            // 再走统一入口；指令经投递写日志，不由这里预写
            AgentLifecycle::Hibernated => {
                let history = self.deps.agent_event_log(&agent_id);
                let config = self
                    .deps
                    .db
                    .as_ref()
                    .and_then(|db| crate::repo::agent_repo::get_config(db, &agent_id))
                    .ok_or_else(|| format!("子 Agent {agent_id} 缺少当前配置"))?;
                let viewed = history.derive_messages()?;
                let runtime = Arc::new(Mutex::new(
                    self.build_sub_runtime(agent_id.clone(), config, viewed)
                        .await,
                ));
                let outcome = AgentRuntime::deliver(
                    &runtime,
                    &self.id,
                    Delivery {
                        message: msg,
                        mode: DeliveryMode::FollowUp,
                        request_id: None,
                        on_done,
                        run_lease: Some(run_lease),
                        wake: true,
                    },
                )
                .await?;
                entry.runtime = Some(runtime);
                outcome
            }
            AgentLifecycle::Released => {
                return Err(format!("子 agent {agent_id} 已释放"));
            }
        };

        let started = matches!(&outcome, Delivered::Started(_));
        if let Delivered::Started(run) = outcome {
            entry.run = Some(run);
        }
        if status != AgentLifecycle::Active {
            entry.status = AgentLifecycle::Active;
            entry.last_active = std::time::Instant::now();
            self.rearm_sub_task(&agent_id, text, &name);
            if let Some(db) = self.deps.db.as_ref() {
                crate::repo::agent_repo::update_status(db, &agent_id, "running", &summary);
            }
        } else if started {
            self.rearm_sub_task(&agent_id, text, &name);
            if let Some(db) = self.deps.db.as_ref() {
                crate::repo::agent_repo::update_status(db, &agent_id, "running", &summary);
            }
        }
        Ok(())
    }

    /// 子 agent 发消息给主 agent（send_to_main 子→主方向）：
    /// 询问或通告结束。注入主 agent 上下文
    pub async fn sub_send_to_main(self: &Arc<Self>, from_id: &str, text: &str) {
        let Some(_lease) = self.work_lease().await else {
            return;
        };
        let notice = format!("[sub agent {}] {text}", self.agent_label(from_id).await);
        self.execution.tasks.notify(crate::agent::tasks::Notice {
            target_agent_id: Some(MAIN_ACTOR.to_string()),
            text: notice,
            scheduled: false,
            source: MessageSource::SubAgent,
        });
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

/// 子 agent 名字规范化：去首尾空白；空 = 无名（空串）。上限 32 字符——
/// 名字是单行条上的短标签，不是句子（越界的截断，不报错）
fn normalize_agent_name(raw: Option<&str>) -> String {
    crate::util::truncate_chars(raw.unwrap_or("").trim(), 32)
}
