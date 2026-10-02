//! AgentRuntime — 执行实体（「agent」在代码里的对应物）
//!
//! 主/子同型：身份（id/kind/parent）、能力（config/permission/context）、运行
//! 状态（state/pending_approval/cancel）都住这里；差异只在出生时填不同字段
//! （new 填 main、new_sub 填 sub + 剔除派发工具），执行（run）完全复用。
//!
//! 执行资源经 RuntimeDeps 注入（registry/tools/hooks/stats/event_tx/persist_fn/
//! control），run 用它起 AgentLoop——不靠外部 SessionManager 装配。
//!
//! 数据侧的账本是 Session（历史可重放重建）；session_id 不挂这里——归属会话由
//! Session 持有本对象表达，落盘键（流 id）是 AgentLoop 的字段；user_context 归
//! ContextManager（环境层），这里不重复持有。成员组织（谁跟谁同会话）也归
//! Session——AgentRuntime 是纯执行实体，不管组织。

use std::collections::VecDeque;
use std::sync::{Arc, RwLock};

use tokio::sync::{broadcast, Mutex};
use tokio_util::sync::CancellationToken;

use crate::agent::context::ContextManager;
use crate::agent::hooks::HookEngine;
use crate::agent::permission::PermissionEngine;
use crate::agent::provider::ModelRegistry;
use crate::agent::runtime::loop_runner::{AgentLoop, PersistFn};
use crate::agent::stats::AgentStats;
use crate::agent::tools::ToolRegistry;
use wem_protocol::context::{ContextPolicy, ViewedMessage};
use wem_protocol::event::{AgentEvent, AgentState};
use wem_protocol::session::{AgentConfig, AgentKind};

const MAX_RECENT_REQUEST_IDS: usize = 128;

/// 等待用户审批的工具调用（运行时状态，oneshot channel 将决定传回 AgentLoop）
pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub tx: tokio::sync::oneshot::Sender<wem_protocol::permission::ApprovalDecision>,
}

/// 等待用户回答的提问（ask_user；与审批并列的交互槽，同一时刻至多一个挂起）
pub struct PendingQuestion {
    /// 回执 = 每问的答案（按 id 映射；选中索引 + 「其它」自由文本）
    pub tx: tokio::sync::oneshot::Sender<Vec<wem_protocol::event::QuestionAnswer>>,
}

/// 排队中的输入（02 末节：steer = 下个 step 并入，followUp = 下个 loop 续跑）
#[derive(Debug, Clone)]
pub struct QueuedInput {
    /// 入队事件（InputQueued）的 id——出队对账与崩溃恢复重投的凭据
    pub id: String,
    /// 完整消息（含多模态附件块——入队时就已构造好，排空直接落流）
    pub message: wem_protocol::message::Message,
}

/// AgentRuntime 的执行依赖——起 loop 需要的外部资源（构造时注入）。
/// 主/子同型，run 复用；差异只在出生时的身份/能力/输出端
#[derive(Clone)]
pub struct RuntimeDeps {
    pub registry: Arc<RwLock<ModelRegistry>>,
    pub tools: Arc<ToolRegistry>,
    pub hooks: Arc<RwLock<HookEngine>>,
    pub stats: Arc<AgentStats>,
    /// 事件通道（主 agent 用会话的，子 agent 用自己新建的）
    pub event_tx: broadcast::Sender<AgentEvent>,
    /// 落盘回调（主写 session_events，子写自己的流）
    pub persist_fn: PersistFn,
}

/// loop 跑完后的回调（子 agent 用它回待机；主 agent 无）
pub type DoneCallback = Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync,
>;

/// 执行实体（主/子 agent 同型；每个活跃 agent 一个实例）
///
/// 权限差异不靠新标识：受限工具集走 config.allowed_tools，不写主历史走
/// persist_fn。设计详见 docs/agent-loop/02-Agent架构概览.md「执行实体」节。
pub struct AgentRuntime {
    /// 会话内唯一身份：主 agent 恒为 "main"，子 agent 派发时分配
    pub id: String,
    /// 主/子角色：谁能收用户输入、谁能派发的判据；树状约束的执法依据
    pub kind: AgentKind,
    /// 派发者 id：子 agent 记主 agent，主 agent 恒 None；结果交回靠它
    pub parent: Option<String>,
    /// Agent 能力配置
    pub config: AgentConfig,
    /// 权限引擎
    pub permission: Arc<Mutex<PermissionEngine>>,
    /// 上下文管理器（per-agent；独立锁——assemble 含 provider 长 await，
    /// 组装期间审批/去重等运行时操作不被阻塞）
    pub context_manager: Arc<Mutex<ContextManager>>,
    /// 当前运行状态
    pub state: AgentState,
    /// 当前等待审批的工具调用
    pub pending_approval: Option<PendingApproval>,
    /// 当前等待回答的提问（ask_user）
    pub pending_question: Option<PendingQuestion>,
    /// 排队输入（忙时投递）：steer 队列在 step 边界并入本轮，
    /// followUp 队列在 loop 终止判定时续跑。排队与出队各自落事件
    ///（InputQueued / InputClaimed），崩溃恢复靠重放
    pub next_step_queue: std::collections::VecDeque<QueuedInput>,
    pub next_loop_queue: std::collections::VecDeque<QueuedInput>,
    /// 当前轮的取消令牌（每轮 start 时替换；abort 只取消当前轮）
    pub cancel: CancellationToken,
    /// 会话级生命周期令牌：后台维护任务（后台压缩等）挂它。与 cancel 的
    /// 分工——轮级 abort 不取消维护任务（已发出的请求跑完不浪费），
    /// 会话销毁（destroy）才 cancel
    pub session_cancel: CancellationToken,
    /// 执行资源（起 loop 用）
    deps: RuntimeDeps,
    active_request_id: Option<String>,
    recent_request_ids: VecDeque<String>,
    /// 执行代数：每次「起一轮执行」加一。迟到的收尾（上一轮的执行结束
    /// 回调）只清自己那代的状态——不加区分会盖掉新一轮刚置的 Running，
    /// busy 门失效、两轮执行并发写同一条流
    pub run_generation: u64,
}

impl AgentRuntime {
    /// 主 agent 构造。global_policy 是全局默认的 context 策略（wem.json
    /// [agent].context_policy），会话覆盖（config.context_policy）优先于它。
    /// initial_context 是恢复场景的重放产物（新建场景传空）。
    /// session_cancel 是会话级令牌（Session 持有原件，这里持 clone）
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: AgentConfig,
        global_policy: &ContextPolicy,
        initial_context: Vec<ViewedMessage>,
        session_cancel: CancellationToken,
        deps: RuntimeDeps,
    ) -> Self {
        let permission = Arc::new(Mutex::new(PermissionEngine::new(&config.working_dir)));
        let policy = config.context_policy.clone()
            .unwrap_or_else(|| global_policy.clone());
        let mut cm = ContextManager::new(policy);
        cm.set_context(initial_context);
        let context_manager = Arc::new(Mutex::new(cm));
        Self {
            id: "main".to_string(),
            kind: AgentKind::Main,
            parent: None,
            config,
            permission,
            context_manager,
            state: AgentState::Idle,
            pending_approval: None,
            pending_question: None,
            next_step_queue: std::collections::VecDeque::new(),
            next_loop_queue: std::collections::VecDeque::new(),
            cancel: CancellationToken::new(),
            session_cancel,
            deps,
            active_request_id: None,
            recent_request_ids: VecDeque::new(),
            run_generation: 0,
        }
    }

    /// 子 agent 构造（派发出生）：id 分配、parent 记启动者、
    /// initial_context = 任务指令（fork 出生走快照，同用此构造——差异只在 initial_context）
    #[allow(clippy::too_many_arguments)]
    pub fn new_sub(
        id: String,
        parent: String,
        config: AgentConfig,
        global_policy: &ContextPolicy,
        initial_context: Vec<ViewedMessage>,
        session_cancel: CancellationToken,
        deps: RuntimeDeps,
    ) -> Self {
        let mut rt = Self::new(config, global_policy, initial_context, session_cancel, deps);
        rt.id = id;
        rt.kind = AgentKind::Sub;
        rt.parent = Some(parent);
        rt
    }

    /// 起一个 AgentLoop 执行一轮 run。session_id 是会话身份（工具上下文寻址、
    /// 后台任务登记；主/子都传所属会话的 id——落盘不经过它，persist 闭包自带键）。
    /// 跑完回 Idle；on_done 是子 agent 的「回待机收尾」回调（主 agent 无）。
    /// 关联函数而非方法：AgentRuntime 不知道自己在哪个 Arc<Mutex> 里，调用方
    /// 持有 Arc<Mutex<AgentRuntime>>（Session.runtime / AgentEntry.runtime）传进来
    pub async fn run(
        runtime: Arc<Mutex<Self>>,
        session_id: String,
        // 触发消息（含附件的多模态消息）；None = 消息已由调用方注入
        //（子 agent 落定通知 / bash 完成 / 排空迁移），这里只启动 loop
        initial_message: Option<wem_protocol::message::Message>,
        on_done: Option<DoneCallback>,
    ) {
        // 一次短锁取齐起 loop 要的东西（clone Arc 后立即放锁，不跨 await）
        let (agent_id, cancel, deps, context_manager, permission, generation) = {
            let rt = runtime.lock().await;
            let agent_id = match rt.kind {
                AgentKind::Main => None,
                AgentKind::Sub => Some(rt.id.clone()),
            };
            (agent_id, rt.cancel.clone(), rt.deps.clone(), rt.context_manager.clone(), rt.permission.clone(), rt.run_generation)
        };
        let loop_runner = AgentLoop::new(
            session_id,
            agent_id,
            deps.registry.clone(),
            deps.tools.clone(),
            deps.event_tx.clone(),
            cancel,
            deps.persist_fn.clone(),
            context_manager,
            permission,
            deps.hooks.clone(),
            deps.stats.clone(),
            runtime.clone(),
        );
        let me = runtime.clone();
        tokio::spawn(async move {
            let _ = loop_runner.run(initial_message).await;
            // 收尾回 Idle（主/子都——下次 start 从 Idle 转 Running）。
            // 带代数检查：这一轮结束后如果已经有人起新一轮（代数变了），
            // 说明 Running 是新一轮的——不能盖
            {
                let mut rt = me.lock().await;
                if rt.run_generation == generation {
                    rt.set_state(AgentState::Idle);
                }
            }
            if let Some(cb) = on_done {
                cb().await;
            }
        });
    }

    pub fn set_state(&mut self, state: AgentState) { self.state = state; }

    /// 入队（忙时投递）：返回排队位次（1-based；「已排队：第 N 位」提示用）
    pub fn enqueue_input(
        &mut self,
        delivery: wem_protocol::session::DeliveryMode,
        id: String,
        message: wem_protocol::message::Message,
    ) -> usize {
        let q = match delivery {
            wem_protocol::session::DeliveryMode::Steer => &mut self.next_step_queue,
            wem_protocol::session::DeliveryMode::FollowUp => &mut self.next_loop_queue,
        };
        q.push_back(QueuedInput { id, message });
        q.len()
    }

    /// 排空 steer 队列（step 边界，组装之前）
    /// 撤回一条排队输入（按 id；steer 与 followUp 两个队列都找）
    pub fn dequeue(&mut self, id: &str) -> Option<QueuedInput> {
        for q in [&mut self.next_step_queue, &mut self.next_loop_queue] {
            if let Some(pos) = q.iter().position(|x| x.id == id) {
                return q.remove(pos);
            }
        }
        None
    }

    pub fn claim_next_step(&mut self) -> Vec<QueuedInput> {
        self.next_step_queue.drain(..).collect()
    }

    /// 排空 followUp 队列（loop 终止判定；非空则不结算、续跑）
    pub fn claim_next_loop(&mut self) -> Vec<QueuedInput> {
        self.next_loop_queue.drain(..).collect()
    }

    /// abort 清理（02 末节 abort 语义）：过时的即时纠正没有意义，清空 steer；
    /// followUp 保留——拼着的话等下次显式 send 时按序消费，不自动续跑
    pub fn clear_next_step(&mut self) {
        self.next_step_queue.clear();
    }

    pub fn begin_request(&mut self, request_id: Option<String>) { self.active_request_id = request_id; }
    pub fn active_request_id(&self) -> Option<&str> { self.active_request_id.as_deref() }

    pub fn is_request_processed(&self, request_id: &str) -> bool {
        self.recent_request_ids.iter().any(|id| id == request_id)
    }

    pub fn finish_request(&mut self) {
        let Some(request_id) = self.active_request_id.take() else { return };
        if self.recent_request_ids.iter().any(|id| id == &request_id) { return };
        self.recent_request_ids.push_back(request_id);
        while self.recent_request_ids.len() > MAX_RECENT_REQUEST_IDS {
            self.recent_request_ids.pop_front();
        }
    }
}
