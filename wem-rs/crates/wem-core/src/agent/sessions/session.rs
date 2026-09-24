//! Session — 会话（运行期对象）：一个会话在内存里的自足代表
//!
//! 房间模型：会话是一个房间，名下成员——一个主 agent（id 恒为 "main"）+
//! 若干子 agent——平铺在成员登记表里。组织归房间：查全景、找审批挂起者、
//! 空闲扫描、销毁取消，全部直接读写成员表，不经过主 agent。
//! AgentRuntime 是纯执行实体（见 runtime/agent.rs），不管组织。
//!
//! 本文件是 Session 概念的全部：定义 + AgentEntry（成员表的行）+ 按分栏
//! 组织的全部方法（基础 / 执行 / 查询设置 / 子 agent 池）。
//! 对外接口的数据形状（错误类型等）在 types.rs；数据侧在 session_events /
//! sessions 表（唯一真相），集合与生命周期在 manager.rs。

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{broadcast, Mutex};

use wem_protocol::context::ViewedMessage;
use wem_protocol::event::{AgentEvent, AgentState};
use wem_protocol::message::{Message, Role};
use wem_protocol::permission::{ApprovalDecision, PermissionRule};
use wem_protocol::session::{AgentConfig, AgentKind, MessageSource, UserContext};

use crate::agent::runtime::loop_runner::PersistFn;
use crate::agent::runtime::{AgentRuntime, DoneCallback};

use super::events::{SessionEvent, MAIN_ACTOR};
use super::exec_context::ExecContext;
use super::types::{ResolvePermissionError, StartChatError, UpdateContextError};
use super::{RosterEntry, SessionRoster};

/// 派发类工具名——子 agent 的默认工具集里排除（树状不生图）
pub(crate) const DISPATCH_TOOLS: &[&str] = &["spawn_agent", "fork_current"];

/// 成员登记表的一行。子 agent 池语义：持久执行体，待机 / 运行 / 休眠三态。
/// 真休眠 = runtime 对象销毁（None），状态只留在 session_events 消息流；
/// 唤醒时从流重放重新实例化
pub(crate) struct AgentEntry {
    /// 休眠时为 None（runtime 已销毁，唤醒时从流重放重建）；
    /// 主 agent 恒为 Some（主 agent 不休眠）
    pub runtime: Option<Arc<Mutex<AgentRuntime>>>,
    /// 任务摘要（list_agents / roster 展示）
    pub summary: String,
    /// 收尾守卫标记：执行正常跑完时仍是 Running，等收尾闭包处理；
    /// 被取消 / 中止时提前改掉，收尾闭包见非 Running 跳过。
    ///（与 runtime.state 是两个东西——那是执行状态机，这是外部干预标记）
    pub status: AgentState,
    /// 最近活跃时刻（空闲超时休眠判断用）
    pub last_active: std::time::Instant,
}

/// 成员快照行：从成员表 clone 出来（id / 摘要 / runtime 句柄），
/// 读锁随收集结束释放——后续 await 不再占成员表的锁
struct MemberSnapshot {
    id: String,
    summary: String,
    runtime: Option<Arc<Mutex<AgentRuntime>>>,
}

pub struct Session {
    /// 会话 id（与 SessionManager 的 map key 同值）
    pub id: String,
    /// 工作空间归属（None = 全局助手会话，不进项目列表）
    pub workspace: Option<String>,
    /// 会话级生命周期令牌：destroy 时取消，本会话全部 agent（含子 agent）
    /// 的后台维护任务挂它。住这里而非 AgentRuntime——每个 agent 若各自
    /// new 一个，destroy 只取消了主 agent 的，子 agent 的取消不到
    pub session_cancel: tokio_util::sync::CancellationToken,
    /// 成员登记表：本会话全部 agent 平铺（key = agent id；主 agent 恒为
    /// "main"，构造时插入、永不删除——表非空不变量由此保证）。
    /// Arc：外部（watchers / control）持句柄并发读写，与 Session 同寿命
    pub(crate) agents: Arc<DashMap<String, AgentEntry>>,
    /// 物化时的主 agent 配置快照（装配时定格；物化用，运行期改配置走
    /// runtime.config + 事件流，不回写这里）
    config_snapshot: AgentConfig,
    /// 事件广播：直接访问，无需锁（subscribe 不该阻塞）
    event_tx: broadcast::Sender<AgentEvent>,
    /// 执行上下文：装配时注入的外部资源，之后不再回调 SessionManager
    pub(crate) exec: ExecContext,
}

impl Session {
    // ─── 构造与基础 ──────────────────────────────────────────

    /// 装配（SessionManager 的 create/load 调用；字段一次到位，
    /// 主 agent 随构造入表——Session 建好即含完整成员）
    pub(crate) fn new(
        id: String,
        workspace: Option<String>,
        session_cancel: tokio_util::sync::CancellationToken,
        main_runtime: Arc<Mutex<AgentRuntime>>,
        config_snapshot: AgentConfig,
        event_tx: broadcast::Sender<AgentEvent>,
        exec: ExecContext,
    ) -> Self {
        let agents = Arc::new(DashMap::new());
        agents.insert(MAIN_ACTOR.to_string(), AgentEntry {
            runtime: Some(main_runtime),
            summary: String::new(),
            status: AgentState::Idle,
            last_active: std::time::Instant::now(),
        });
        Self { id, workspace, session_cancel, agents, config_snapshot, event_tx, exec }
    }

    /// 主 agent 运行时句柄（调用方自己 lock）。主 agent 恒在表里（构造
    /// 插入、无删除路径），expect 只在内存被破坏时触发
    pub fn runtime(&self) -> Arc<Mutex<AgentRuntime>> {
        self.agents.get(MAIN_ACTOR)
            .and_then(|e| e.runtime.clone())
            .expect("主 agent 恒在成员表")
    }

    /// 成员登记表句柄（watchers / control 持有并发读写用）
    pub(crate) fn agents_map(&self) -> Arc<DashMap<String, AgentEntry>> {
        self.agents.clone()
    }

    /// 子 agent 数量（池上限判断用）。表里除主 agent 外全是子 agent
    pub(crate) fn sub_count(&self) -> usize {
        self.agents.len() - 1
    }

    /// 子成员快照（锁外读取的第一步）：主 agent 之外全部成员的
    /// id / 摘要 / runtime 句柄——收集完读锁即释放
    fn sub_snapshots(&self) -> Vec<MemberSnapshot> {
        self.agents.iter()
            .filter(|e| e.key() != MAIN_ACTOR)
            .map(|e| MemberSnapshot {
                id: e.key().clone(),
                summary: e.value().summary.clone(),
                runtime: e.value().runtime.clone(),
            })
            .collect()
    }

    /// 事件通道（订阅本会话主 agent 的实时事件）
    pub fn event_sender(&self) -> broadcast::Sender<AgentEvent> {
        self.event_tx.clone()
    }

    /// 物化配置快照（装配时定格的 AgentConfig clone；force_compact 等落盘场景用）
    pub(crate) fn config_snapshot(&self) -> AgentConfig {
        self.config_snapshot.clone()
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

    /// 会话全景：成员表 + 后台 bash（bash 登记在全局表，按会话过滤——
    /// 它归位进房间是后续独立事项）
    pub async fn roster(&self) -> SessionRoster {
        // 快照后锁外读状态：成员表的读锁不跨 await（跨了会堵住同分片的
        // 写操作——spawn / complete / cancel 全排队）
        let main_runtime = self.runtime();
        let snapshot = self.sub_snapshots();
        let main_status = {
            let rt = main_runtime.lock().await;
            format!("{:?}", rt.state).to_lowercase()
        };
        let mut sub_agents = Vec::new();
        for m in snapshot {
            // 休眠成员（runtime 已销毁）状态由 None 直接表达，不占锁
            let status = match &m.runtime {
                None => "hibernated".to_string(),
                Some(rt) => {
                    let s = format!("{:?}", rt.lock().await.state);
                    s.to_lowercase()
                }
            };
            sub_agents.push(RosterEntry { id: m.id, summary: m.summary, status });
        }
        SessionRoster {
            main_agent: RosterEntry {
                id: MAIN_ACTOR.to_string(),
                summary: main_status.clone(),
                status: main_status,
            },
            sub_agents,
            background_bash: self.exec.tools.background_manager()
                .list_rows_by_session(&self.id)
                .into_iter()
                .map(|row| RosterEntry {
                    id: row.id,
                    summary: row.summary,
                    status: row.status,
                })
                .collect(),
        }
    }

    // ─── 执行（起一轮 / 打断 / 审批 / 压缩 / 后台回流）────────

    /// 启动一轮对话。事件不随返回值交给调用方——所有会话的 AgentEvent 经
    /// 全局汇聚通道广播（subscribe_all_events），daemon 每连接一个转发任务
    /// 推给客户端，与发起连接解耦。
    /// 门检在锁内原子完成：忙拒绝 / 幂等重试放行 / 空闲置 Running + 换令牌
    pub async fn start_chat(&self, user_msg: String, request_id: Option<String>) -> Result<(), StartChatError> {
        let runtime = self.runtime();
        let normalized_request_id = normalize_request_id(request_id);
        let mut idempotent_retry = false;
        {
            let mut rt = runtime.lock().await;
            if let Some(req_id) = normalized_request_id.as_deref() {
                if rt.is_request_processed(req_id) {
                    return Err(StartChatError::DuplicateRequestId);
                }
                if matches!(rt.state, AgentState::Running | AgentState::WaitingApproval) {
                    if rt.active_request_id() == Some(req_id) {
                        idempotent_retry = true;
                    } else {
                        return Err(StartChatError::SessionBusy);
                    }
                } else {
                    rt.set_state(AgentState::Running);
                    rt.run_generation += 1;
                    rt.begin_request(Some(req_id.to_string()));
                    // 新一轮：换全新的取消令牌（CancellationToken 一次取消即永久，
                    // 不换则上一轮 abort 的旧令牌会让本轮执行一起步就退出）
                    rt.cancel = tokio_util::sync::CancellationToken::new();
                }
            } else {
                if matches!(rt.state, AgentState::Running | AgentState::WaitingApproval) {
                    return Err(StartChatError::SessionBusy);
                }
                rt.set_state(AgentState::Running);
                rt.run_generation += 1;
                rt.begin_request(None);
                rt.cancel = tokio_util::sync::CancellationToken::new();
            }
        }

        if idempotent_retry {
            return Ok(()); // 事件经全局通道广播，重试方订阅即可收到
        }

        // 主 agent 的执行：无完成回调（run 结束即回 Idle）
        AgentRuntime::run(runtime, self.id.clone(), user_msg, None).await;
        Ok(())
    }

    /// 中止当前正在进行的轮次：取消的是 runtime 里「这一轮」的令牌，不是
    /// 会话本身——下一轮 start 会换新令牌，会话可继续用
    pub async fn abort(&self) {
        self.runtime().lock().await.cancel.cancel();
    }

    /// 审批决定路由：挂起者可能是主 agent，也可能是任一子 agent
    ///（Ask 决定写进各自 runtime 的 pending_approval）。先查主，没有再查子
    pub async fn resolve_permission(&self, decision: ApprovalDecision) -> Result<(), ResolvePermissionError> {
        let main_rt = self.runtime();
        let main_pending = main_rt.lock().await.pending_approval.take();
        let (pending, rt_arc) = match main_pending {
            Some(p) => (p, main_rt),
            // 主没有 → 遍历成员表找挂起者（休眠成员 runtime 为 None，跳过）。
            // 快照后锁外取：成员表读锁不跨 await
            None => {
                let sub_runtimes: Vec<Arc<Mutex<AgentRuntime>>> = self.agents.iter()
                    .filter(|e| e.key() != MAIN_ACTOR)
                    .filter_map(|e| e.value().runtime.clone())
                    .collect();
                let mut found = None;
                for sub_rt in sub_runtimes {
                    let p = sub_rt.lock().await.pending_approval.take();
                    if let Some(p) = p {
                        found = Some((p, sub_rt));
                        break;
                    }
                }
                found.ok_or(ResolvePermissionError::NoPendingApproval)?
            }
        };
        {
            let mut rt = rt_arc.lock().await;
            if rt.state == AgentState::WaitingApproval {
                rt.set_state(AgentState::Running);
            }
        }
        pending.tx.send(decision)
            .map_err(|_| ResolvePermissionError::ApprovalChannelClosed)
    }

    /// 手动触发压缩（/compact 命令用）。走与自动压缩同一条 compact 管线。
    /// 与执行互斥：自动压缩在执行间隙执行，手动压缩必须避开进行中的
    /// 执行——检查与占位在同一把 runtime 锁内完成（start_chat 的检查+置
    /// Running 也在锁内），压缩期间新执行被 SessionBusy 拒绝
    pub async fn force_compact(&self) -> Result<(), String> {
        let runtime = self.runtime();
        let cm = {
            let mut rt = runtime.lock().await;
            if matches!(rt.state, AgentState::Running | AgentState::WaitingApproval) {
                return Err("会话进行中，完成当前回复后再压缩".to_string());
            }
            // 占位（不发事件）：压缩期间 start_chat 因 Running 拒绝新执行
            rt.set_state(AgentState::Running);
            rt.context_manager.clone()
        };

        // 路由：policy.compact_model 优先（provider 成对换；对齐后台压缩的路由），
        // 未配置或查不到回退会话当前模型
        let session_model = runtime.lock().await.config.model.clone();
        let compact_model = cm.lock().await.policy().compact_model.clone();
        let route = {
            let registry = self.exec.registry.read().expect("registry lock poisoned");
            match compact_model.filter(|m| registry.resolve(m).is_some()) {
                Some(m) => registry.resolve_route(&m),
                None => registry.resolve_route(&session_model),
            }
        };
        let persist: PersistFn = self.exec.main_persist_fn(self.id.clone(), self.workspace.clone(), self.config_snapshot());
        let result = match route {
            Ok((model, provider)) => {
                cm.lock().await.compact(
                    MAIN_ACTOR,
                    provider.as_ref(), &model, &persist,
                ).await
            }
            Err(e) => Err(e),
        };
        // 恢复空闲（成功失败都恢复——占位只为了压缩期间的互斥）
        runtime.lock().await.set_state(AgentState::Idle);
        result
    }

    /// 注入消息到主 agent 上下文并按需启动执行。
    /// 忙（Running/WaitingApproval）：只注入——下一个 step 边界看到（steer 语义）。
    /// 空闲：注入 + 起新执行（无触发消息模式）。这是所有非用户输入的
    /// 统一入口（子 agent 落定 / 汇报 / bash 完成）
    pub async fn inject_and_start(&self, text: &str, source: MessageSource) {
        let runtime = self.runtime();
        // 一个动作两步：persist 落 session 流 + append 进主 agent 上下文
        let msg = Message::user(text.to_string());
        self.exec.append_event(
            &self.id, "system",
            &SessionEvent::Message { message: msg.clone(), source: Some(source) },
        );
        {
            let mut rt = runtime.lock().await;
            let idle = !matches!(rt.state, AgentState::Running | AgentState::WaitingApproval);
            rt.context_manager.lock().await.append_message(msg, Some(source));
            if idle {
                rt.set_state(AgentState::Running);
                rt.run_generation += 1;
                rt.cancel = tokio_util::sync::CancellationToken::new();
            } else {
                return; // 忙：只注入，不打断
            }
        }
        // 空闲：起新执行消化注入（无触发消息）
        AgentRuntime::run(runtime, self.id.clone(), String::new(), None).await;
    }

    // ─── 查询与设置 ──────────────────────────────────────────

    /// 用户上下文更新（归 ContextManager——环境层）
    pub async fn update_user_context(&self, ctx: UserContext) -> Result<(), UpdateContextError> {
        let runtime = self.runtime();
        runtime.lock().await.context_manager.lock().await.set_user_context(ctx);
        Ok(())
    }

    /// 消息投影（session.get RPC 用）：从主 agent 的内存上下文取，剥掉来源标记
    pub async fn messages(&self) -> Vec<Message> {
        let runtime = self.runtime();
        let cm = runtime.lock().await.context_manager.clone();
        cm.lock().await.context_messages()
    }

    /// 会话权限规则快照（/permissions 命令用；deny 组在前、组内按来源优先级）
    pub async fn list_permissions(&self) -> Vec<PermissionRule> {
        let runtime = self.runtime();
        let permission = runtime.lock().await.permission.clone();
        permission.lock().await.list_rules()
    }

    pub async fn set_model(&self, model: String) -> Result<(), String> {
        let runtime = self.runtime();
        self.exec.registry.read().expect("registry lock poisoned").resolve_route(&model)?;
        runtime.lock().await.config.model = model;
        Ok(())
    }

    /// 会话级思考档位（运行时覆盖；daemon 重启后回到 meta 快照值）
    pub async fn set_thinking(&self, thinking: Option<String>) {
        let runtime = self.runtime();
        runtime.lock().await.config.thinking = thinking;
    }

    // ─── 子 agent 池（出生 / 生命周期 / 通信 / 休眠 / 唤醒）──

    /// 派发一个子 agent（spawn_agent 工具的内部实现）。
    /// 异步：立即返回 agent_id，子 agent 的执行在后台跑。
    /// 任务指令作为初始上下文注入（source=User——对子 agent 来说主 agent 就是任务发起者）
    pub async fn spawn_sub_agent(
        self: &Arc<Self>,
        task: &str,
        tools_override: Option<Vec<String>>,
    ) -> Result<String, String> {
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        let main_runtime = self.runtime();
        let mut config = main_runtime.lock().await.config.clone();
        // 池上限：待机 + 运行 + 休眠都占名额，到顶需先释放一个（鼓励主动释放）
        let max = *self.exec.max_sub_agents.read().expect("max_sub_agents lock poisoned");
        if self.sub_count() >= max {
            return Err(format!(
                "子 agent 池已满（{}/{}）：先释放一个不再需要的子 agent 再新建",
                self.sub_count(), max
            ));
        }
        // 工具集：显式指定用指定的；缺省继承主 agent。两条路都要剔除派发类
        // ——树状不生图是不变量，不受显式指定影响
        config.allowed_tools = match tools_override {
            Some(mut t) if !t.is_empty() => {
                t.retain(|name| !DISPATCH_TOOLS.contains(&name.as_str()));
                t
            }
            _ => {
                let mut inherited = config.allowed_tools.clone();
                inherited.retain(|t| !DISPATCH_TOOLS.contains(&t.as_str()));
                inherited
            }
        };
        // 专用 system prompt：身份段写明子 agent 职责，工具/环境段组装时自动追加
        config.system_prompt_override = Some(
            crate::agent::context::sub_agent_identity_section(MAIN_ACTOR, task),
        );

        // 初始上下文 = 任务指令
        let initial_context = vec![ViewedMessage::new(Message::user(task.to_string()), Some(MessageSource::User))];
        let runtime = Arc::new(Mutex::new(self.build_sub_runtime(
            agent_id.clone(), config.clone(), initial_context,
        ).await));

        // 子 agent 流的 Meta 事件（config 入流：唤醒时从流恢复 config，
        // 与主 agent 的物化同构——无需额外快照存 config）
        self.exec.append_event(&agent_id, MAIN_ACTOR, &SessionEvent::Meta {
            workspace: self.workspace.clone(),
            main_agent: config,
        });
        // 任务指令也要入流：唤醒时上下文从流重放（derive_messages），
        // 只进内存的话休眠一轮任务就丢了
        self.exec.append_event(&agent_id, MAIN_ACTOR, &SessionEvent::Message {
            message: Message::user(task.to_string()),
            source: Some(MessageSource::User),
        });

        // 登记：成员表 + agents 表
        let summary = crate::util::truncate_chars(task.trim(), 80);
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::insert_running(
                db, &agent_id, &self.id, MAIN_ACTOR, &summary, &crate::util::now_iso(),
            );
        }
        self.agents.insert(agent_id.clone(), AgentEntry {
            runtime: Some(runtime.clone()),
            summary,
            status: AgentState::Running,
            last_active: std::time::Instant::now(),
        });

        // 起执行：跑完回待机（无触发消息——任务已在初始上下文）
        self.start_sub_loop(&runtime, &agent_id).await;
        Ok(agent_id)
    }

    /// 构造子 agent 的 runtime（spawn 出生 / 唤醒重建共用）：
    /// 自建事件通道（转发任务带 agent_id 汇入全局）+ 子流 persist
    async fn build_sub_runtime(
        &self,
        agent_id: String,
        config: AgentConfig,
        initial_context: Vec<ViewedMessage>,
    ) -> AgentRuntime {
        let (sub_tx, _) = broadcast::channel(256);
        self.exec.forward_events(&self.id, Some(agent_id.clone()), &sub_tx);
        let deps = self.exec.runtime_deps(sub_tx, self.exec.sub_persist_fn(agent_id.clone()));
        let mut sub = AgentRuntime::new_sub(
            agent_id,
            MAIN_ACTOR.to_string(),
            config,
            &self.exec.global_policy,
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
    async fn start_sub_loop(self: &Arc<Self>, runtime: &Arc<Mutex<AgentRuntime>>, agent_id: &str) {
        let on_done: DoneCallback = {
            let session = self.clone();
            let agent_id = agent_id.to_string();
            Arc::new(move || {
                let session = session.clone();
                let agent_id = agent_id.clone();
                Box::pin(async move { session.complete_sub_agent(&agent_id).await })
            })
        };
        AgentRuntime::run(runtime.clone(), self.id.clone(), String::new(), Some(on_done)).await;
    }

    /// 子 agent 完成一轮任务：回待机（Idle），不落定。池语义下子 agent 是
    /// 持久执行体，干完等下次派活，空闲超时才休眠——这里只更新状态与摘要。
    /// 守卫：状态已非 Running（被取消 / 释放处理）就跳过，不覆盖
    pub async fn complete_sub_agent(self: &Arc<Self>, agent_id: &str) {
        {
            let Some(entry) = self.agents.get(agent_id) else { return };
            if entry.value().status != AgentState::Running {
                return; // 已被取消 / 释放处理，不覆盖
            }
        }
        // 摘要 = 最后一条 assistant 文本的尾部（没有则提示无输出）
        let summary = {
            let Some(runtime) = self.agents.get(agent_id).and_then(|e| e.value().runtime.clone()) else { return };
            let cm = runtime.lock().await.context_manager.clone();
            let cm = cm.lock().await;
            cm.context().iter().rev()
                .find(|v| v.message.role == Role::Assistant)
                .and_then(|v| v.message.text_content().map(str::to_string))
                .map(|t| crate::util::truncate_chars(t.trim(), 400))
                .unwrap_or_else(|| "(无文本输出)".into())
        };
        if let Some(mut entry) = self.agents.get_mut(agent_id) {
            let rt = entry.value_mut().runtime.clone();
            entry.value_mut().status = AgentState::Idle;
            entry.value_mut().last_active = std::time::Instant::now();
            drop(entry);
            // 执行收尾设了 Completed，这里覆盖回 Idle（子 agent 的常态是待机）
            if let Some(rt) = rt {
                rt.lock().await.set_state(AgentState::Idle);
            }
        }
        // 持久登记更新为待机（状态列随生命周期走，不再是终态）
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::update_status(db, agent_id, "idle", &summary);
        }
        // 通知主 agent：干完一轮转入待机（细节用 agent_log 读）
        let notice = format!("[sub agent {agent_id} 完成，转入待机] {summary}");
        self.inject_and_start(&notice, MessageSource::SubAgent).await;
    }

    /// 中止子 agent 当前任务（cancel_agent 的内部实现）：取消执行，回待机。
    /// 不释放——子 agent 保留，可再次派活。提前标 Idle，执行退出闭包调
    /// complete 时守卫跳过，不覆盖这里的待机标记
    pub async fn cancel_sub_agent(&self, agent_id: &str) -> Result<(), String> {
        let Some(entry) = self.agents.get(agent_id) else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        if entry.value().status != AgentState::Running {
            return Err(format!("子 agent {agent_id} 未在运行（{:?}）", entry.value().status));
        }
        let runtime = entry.value().runtime.clone();
        drop(entry);
        if let Some(rt) = runtime.as_ref() {
            rt.lock().await.cancel.cancel();
        }
        if let Some(mut e) = self.agents.get_mut(agent_id) {
            e.value_mut().status = AgentState::Idle;
            e.value_mut().last_active = std::time::Instant::now();
        }
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::update_status(db, agent_id, "idle", "被主 agent 中止");
        }
        Ok(())
    }

    /// 释放子 agent（release_agent 工具）：完全删除——移出成员表、删登记、
    /// 删自己的执行流（session_events 里键 = agent_id 的行）。腾出池名额
    pub async fn release_sub_agent(&self, agent_id: &str) -> Result<(), String> {
        let Some(entry) = self.agents.get(agent_id) else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        // 运行中的先取消执行，再移除（执行退出闭包 complete 会发现条目已删，安全返回）
        if entry.value().status == AgentState::Running
            && let Some(rt) = entry.value().runtime.as_ref() {
                rt.lock().await.cancel.cancel();
            }
        drop(entry);
        self.agents.remove(agent_id);
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::delete_agent(db, agent_id);
            // 执行流一并删（成员表没了它，留着就是无主数据）
            let conn = crate::repo::init::lock_db(db);
            let _ = crate::repo::session_repo::delete_session(&conn, agent_id);
        }
        Ok(())
    }

    /// fork 当前主 agent 到后台（fork_current 工具）：克隆主 runtime 成子 agent
    /// （保留上下文与权限的运行时状态），主 agent 让出前台（cancel 当前执行回空闲）
    pub async fn fork_current(self: &Arc<Self>) -> Result<String, String> {
        let main_runtime = self.runtime();
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        let max = *self.exec.max_sub_agents.read().expect("max_sub_agents lock poisoned");
        if self.sub_count() >= max {
            return Err(format!("子 agent 池已满（{}/{}）：先释放一个再 fork", self.sub_count(), max));
        }
        // 克隆主 runtime 状态，改身份成子 agent（id/parent/kind），
        // 并剔除派发工具——树状不生图是不变量，fork 的子 agent 也不能再派
        let mut cp = main_runtime.lock().await.checkpoint().await;
        cp.id = agent_id.clone();
        cp.parent = Some(MAIN_ACTOR.to_string());
        cp.kind = AgentKind::Sub;
        cp.config.allowed_tools.retain(|t| !DISPATCH_TOOLS.contains(&t.as_str()));
        // 子 agent 的执行端与主分流：自己的事件通道 + 子流 persist
        let (sub_tx, _) = broadcast::channel(256);
        self.exec.forward_events(&self.id, Some(agent_id.clone()), &sub_tx);
        let deps = self.exec.runtime_deps(sub_tx, self.exec.sub_persist_fn(agent_id.clone()));
        let restored = AgentRuntime::from_checkpoint(cp.clone(), self.session_cancel.clone(), deps);
        let runtime = Arc::new(Mutex::new(restored));

        // fork 出生的 config 与继承的全部上下文都要入流（唤醒时从流重放，
        // 与 spawn 出生同构）：只进内存的话，休眠一轮继承的对话就全丢了
        self.exec.append_event(&agent_id, MAIN_ACTOR, &SessionEvent::Meta {
            workspace: self.workspace.clone(),
            main_agent: cp.config,
        });
        for viewed in &cp.context {
            self.exec.append_event(&agent_id, MAIN_ACTOR, &SessionEvent::Message {
                message: viewed.message.clone(),
                source: viewed.source,
            });
        }
        // 登记 + 注册
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::insert_running(
                db, &agent_id, &self.id, MAIN_ACTOR, "fork 自主 agent", &crate::util::now_iso(),
            );
        }
        self.agents.insert(agent_id.clone(), AgentEntry {
            runtime: Some(runtime.clone()),
            summary: "fork 自主 agent".into(),
            status: AgentState::Running,
            last_active: std::time::Instant::now(),
        });
        // 起子执行
        self.start_sub_loop(&runtime, &agent_id).await;
        // 主 agent 让出：cancel 当前执行，收尾回空闲接新输入
        main_runtime.lock().await.cancel.cancel();
        Ok(agent_id)
    }

    /// 空闲休眠扫描（单个会话）：Idle 且超过 timeout → 真休眠（销毁 runtime，
    /// 释放内存）。状态在 session_events 流（键 = agent_id），唤醒时
    /// 从流重放。由 watchers 的定时循环调用
    pub async fn hibernate_idle_sub_agents(&self, timeout: std::time::Duration) {
        // 两段式：先在迭代里筛出候选（迭代持有的读锁未释放时对同一分片
        // 加写锁会自己锁死自己），锁外再逐个改写
        let candidates: Vec<String> = self.agents.iter()
            .filter(|e| {
                e.key() != MAIN_ACTOR // 主 agent 不休眠
                    && e.value().status == AgentState::Idle
                    && e.value().last_active.elapsed() >= timeout
            })
            .map(|e| e.key().clone())
            .collect();
        for key in candidates {
            // 复查：筛选到改写的间隙里可能已被派活（Running）——
            // 不复查会盖掉并发转态、丢掉活的 runtime
            let hibernated = {
                let Some(mut e) = self.agents.get_mut(&key) else { continue };
                if e.value().status != AgentState::Idle {
                    continue;
                }
                // 真休眠：销毁 runtime 对象（None 释放内存）。执行已结束，
                // runtime 的 Arc 只有成员表持有，置 None 即真正 drop
                e.value_mut().status = AgentState::Hibernated;
                e.value_mut().runtime = None;
                true
            };
            if hibernated
                && let Some(db) = self.exec.db.as_ref() {
                    crate::repo::agent_repo::update_status(db, &key, "hibernated", "");
                }
        }
    }

    /// 主 agent 给子 agent 派活 / 追加指令（send_to_agent 主→子方向）。
    /// 透明处理三态：Running 追加指令、Idle 起执行派活、
    /// Hibernated 唤醒（从流重放重建 runtime）再派活。唤醒对上层透明
    pub async fn send_to_sub_agent(
        self: &Arc<Self>,
        agent_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let status = {
            let entry = self.agents.get(agent_id)
                .ok_or_else(|| format!("子 agent {agent_id} 不存在"))?;
            entry.value().status.clone()
        };
        // 事件入流（来源 User：主 agent 是子的任务发起者）
        let msg = Message::user(text.to_string());
        self.exec.append_event(agent_id, MAIN_ACTOR, &SessionEvent::Message { message: msg.clone(), source: Some(MessageSource::User) });

        match status {
            // 运行中：追加指令，执行下一轮看到（steer 语义）
            AgentState::Running | AgentState::WaitingApproval => {
                if let Some(rt) = self.agents.get(agent_id).and_then(|e| e.value().runtime.clone()) {
                    rt.lock().await.context_manager.lock().await.append_message(msg, Some(MessageSource::User));
                }
            }
            // 待机：派活——注入 + 起执行
            AgentState::Idle => {
                let Some(runtime) = self.agents.get(agent_id).and_then(|e| e.value().runtime.clone()) else {
                    return Err(format!("子 agent {agent_id} 状态异常"));
                };
                let cm = runtime.lock().await.context_manager.clone();
                cm.lock().await.append_message(msg, Some(MessageSource::User));
                if let Some(mut e) = self.agents.get_mut(agent_id) {
                    e.value_mut().status = AgentState::Running;
                    e.value_mut().last_active = std::time::Instant::now();
                }
                self.start_sub_loop(&runtime, agent_id).await;
            }
            // 休眠：唤醒——从 session_events 流重放（Meta 恢复 config + derive 恢复 context）重建 runtime
            AgentState::Hibernated => {
                let (config, viewed) = {
                    let db = self.exec.db.as_ref().ok_or_else(|| "无 DB".to_string())?;
                    let conn = crate::repo::init::lock_db(db);
                    let events = crate::repo::session_repo::load_events(&conn, agent_id).map_err(|e| e.to_string())?;
                    let mut config = AgentConfig::default();
                    for r in &events {
                        if let SessionEvent::Meta { main_agent, .. } = &r.event {
                            config = main_agent.clone();
                        }
                    }
                    let viewed = crate::repo::session_repo::derive_messages(&conn, agent_id).unwrap_or_default();
                    (config, viewed)
                };
                // 消息已在本函数开头写入子流，derive_messages 重放时已包含——
                // 不再向内存上下文重复 append（重复则唤醒后同一条指令出现两次）
                let runtime = Arc::new(Mutex::new(self.build_sub_runtime(
                    agent_id.to_string(), config, viewed,
                ).await));
                if let Some(mut e) = self.agents.get_mut(agent_id) {
                    e.value_mut().runtime = Some(runtime.clone());
                    e.value_mut().status = AgentState::Running;
                    e.value_mut().last_active = std::time::Instant::now();
                }
                self.start_sub_loop(&runtime, agent_id).await;
            }
            _ => {
                return Err(format!("子 agent {agent_id} 状态异常（{:?}）", status));
            }
        }
        Ok(())
    }

    /// 子 agent 发消息给主 agent（send_to_agent 子→主方向）：
    /// 询问或通告结束。注入主 agent 上下文
    pub async fn sub_send_to_main(self: &Arc<Self>, from_id: &str, text: &str) {
        let notice = format!("[sub agent {from_id}] {text}");
        self.inject_and_start(&notice, MessageSource::SubAgent).await;
    }

    /// 名下子 agent 列表渲染（list_agents 用；无子 agent 返回 None）
    pub async fn list_sub_agents(&self) -> Option<String> {
        if self.sub_count() == 0 {
            return None;
        }
        // 快照后锁外读状态：成员表读锁不跨 await
        let snapshot = self.sub_snapshots();
        let mut lines = Vec::new();
        for m in snapshot {
            // 休眠成员（runtime 已销毁）状态由 None 直接表达
            let status = match &m.runtime {
                None => "hibernated".to_string(),
                Some(rt) => {
                    let s = format!("{:?}", rt.lock().await.state);
                    s.to_lowercase()
                }
            };
            lines.push(format!("{} | {} | {}", m.id, status, m.summary));
        }
        Some(lines.join("\n"))
    }

    /// 子 agent 存档尾部（agent_log 用）：session_events 尾 n 条投影成文本
    pub async fn agent_log_tail(&self, agent_id: &str, n: usize) -> Option<String> {
        let db = self.exec.db.as_ref()?;
        let conn = crate::repo::init::lock_db(db);
        let events = crate::repo::session_repo::tail_events(&conn, agent_id, n);
        let mut lines = Vec::with_capacity(events.len());
        for event in events {
            lines.push(match event {
                SessionEvent::Message { message, .. } => match message.text_content() {
                    Some(text) => format!("[{:?}] {}", message.role, crate::util::truncate_chars(text.trim(), 200)),
                    None => continue,
                },
                SessionEvent::LoopStart { .. } => "── loop ──".to_string(),
                SessionEvent::LoopEnd { reason, .. } => format!("── loop 结束（{reason:?}）──"),
                SessionEvent::CompactBoundary { .. } => "── 上下文压缩 ──".to_string(),
                SessionEvent::Meta { .. }
                | SessionEvent::TaskForked { .. }
                | SessionEvent::TaskSettled { .. } => continue,
            });
        }
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }
}

/// request_id 归一化：空串视为 None（旧协议 / 内存直连不带 id）
fn normalize_request_id(request_id: Option<String>) -> Option<String> {
    request_id.filter(|id| !id.is_empty())
}
