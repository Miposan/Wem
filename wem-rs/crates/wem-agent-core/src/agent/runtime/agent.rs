//! AgentRuntime — 执行实体（「agent」在代码里的对应物）
//!
//! 主/子同型：身份（id/kind/parent）、能力（config/permission/context）、运行
//! 状态（state/pending_interaction/cancel）都住这里；差异只在出生时填不同字段
//! （new 填 main、new_sub 填 sub + 剔除派发工具），执行（run）完全复用。
//!
//! 执行资源经 RuntimeDeps 注入（models/tools/execution/hooks/stats/sink/
//! persist_fn），run 用它起 AgentLoop——不靠外部装配。
//!
//! 数据侧的账本在上层（历史可重放重建）；作用域关联键不挂这里——归属由上层
//! 持有本对象表达，落盘键（流 id）是 AgentLoop 的字段；user_context 归
//! ContextManager（环境层），这里不重复持有。成员组织（谁跟谁同一个作用域）
//! 也归上层——AgentRuntime 是纯执行实体，不管组织。

use std::collections::VecDeque;
use std::sync::{Arc, RwLock};

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::agent::context::{ContextLimits, ContextPolicy, ContextProject, ContextTransform};
use crate::agent::context::{ContextManager, effective_context_budget};
use crate::agent::events::AgentUpdate;
use crate::agent::hook::HookEngine;
use crate::agent::inbox::DeliveryTiming;
use crate::agent::ledger::LedgerMessage;
use crate::agent::ledger::{InputCommand, InputPersistFn, PersistFn};
use crate::agent::permission::PermissionEngine;
use crate::agent::question::{Question, QuestionReply};
use crate::agent::runtime::AgentKind;
use crate::agent::runtime::config::AgentConfig;
use crate::agent::runtime::loop_runner::AgentLoop;
use crate::agent::runtime::resources::ExecutionResources;
use crate::agent::runtime::tool_gate::{ToolGate, ToolRunner};
use crate::agent::tool_stats::AgentStats;
use crate::agent::tools::EventSink;
use crate::agent::tools::HistoryQuerySource;
use crate::agent::tools::ToolRegistry;
use wem_provider::ModelRegistry;

const MAX_RECENT_REQUEST_IDS: usize = 128;

// ─── 运行状态与待处理交互 ─────────────────────────────────────

/// 一个 Agent 当前 Run 的执行状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRunState {
    Idle,
    Running,
    WaitingForUser,
    /// 一轮的收尾态（正常完成 / 取消共用：取消也是「这一轮结束了」，
    /// 与 RunOutcome::Cancelled 的区分由 RunEnded 事件携带）
    Settled,
    Error,
}

impl AgentRunState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::WaitingForUser => "waiting_for_user",
            Self::Settled => "settled",
            Self::Error => "error",
        }
    }
}

/// 一次待批的工具调用：用户要看到的全部事实。
/// 回执通道不在这里——它是运行时与 AgentLoop 之间的事，不是这条事实的一部分
#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    /// 本次审批的全局唯一 id；与 PermissionRequired 事件及回执参数一致
    pub approval_id: String,
    pub tool_name: String,
    pub args: serde_json::Value,
    pub message: String,
    pub reason: crate::agent::permission::DecisionReason,
    pub suggestions: Vec<crate::agent::permission::RuleUpdate>,
}

/// 一次待答的提问（ask_user）：问什么，以及非阻塞问题的自动解决窗口
#[derive(Debug, Clone)]
pub struct QuestionRequest {
    pub questions: Vec<Question>,
    pub auto_resolution_ms: Option<u64>,
}

/// 当前 Run 等待用户处理的唯一交互：事实 + 回执通道。
///
/// 审批和提问共用同一个等待槽，避免两个 Option 同时存在。事实（*Request）
/// 是可克隆的那一面：快照投影读它，回执通道不进快照
pub enum PendingInteraction {
    Approval {
        request: ApprovalRequest,
        reply: tokio::sync::oneshot::Sender<crate::agent::permission::ApprovalDecision>,
    },
    Question {
        /// 回执 = 每问的答案（按 id 映射；选中索引 + 「其它」自由文本）+ 结束原因
        reply: tokio::sync::oneshot::Sender<QuestionReply>,
        request: QuestionRequest,
    },
}

/// 待投递的消息：内容 + 投递时机 + 来源（三者并列的字段；来源不藏在
/// LedgerMessage 里——盘上的 LedgerMessage 只有 sender / kind / content）。
/// 所有来源共用这一条队列（统一管理），投递点只有一个（step 边界）；
/// 来源决定队列内优先级与是否进对话流（见 InboundSource）
#[derive(Debug, Clone)]
pub struct PendingMessage {
    /// 入队账（InputQueued）的 id——出队对账与崩溃恢复重投的凭据
    pub id: String,
    /// 完整消息（含多模态附件块——入队时就已构造好，投递直接写入消息历史）
    pub message: crate::agent::ledger::LedgerMessage,
    /// 最早什么时候能投递
    pub timing: DeliveryTiming,
    /// 来源：排序权重与界面渲染都看它
    pub source: crate::agent::inbox::InboundSource,
}

/// 一次投递请求：要投的消息 + 它的投递参数
pub struct Delivery {
    /// 完整消息（含多模态附件块——入队时就已构造好，投递直接写入消息历史）
    pub message: crate::agent::ledger::LedgerMessage,
    /// 来源：谁发的（排序与渲染依据）
    pub source: crate::agent::inbox::InboundSource,
    /// 投递档位：并入当前轮 / 等本轮结束
    pub mode: crate::agent::inbox::DeliveryTiming,
    /// 用户请求的幂等键（仅用户消息带；起轮时记账用）
    pub request_id: Option<String>,
    /// 起轮后的完成回调（子 agent 回待机用；主 agent 无）
    pub on_done: Option<DoneCallback>,
    /// 本次投递若真正起 Run，则由执行任务接管的会话读租约。忙时只入队，
    /// 租约在函数返回时释放；空闲起轮时移动到后台任务，直到 loop 与回调
    /// 都结束才释放。这样 destroy 的写租约等待的是执行本身。
    pub run_lease: Option<WorkLease>,
    /// 空闲时要不要起一轮。false = 只入队（如任务进度报告：
    /// 内容不丢，等下次本来就要动起来的 step 边界）
    pub wake: bool,
}

/// 投递结果：调用方据此决定要不要提示用户「已排队」
#[derive(Debug)]
pub enum Delivered {
    /// 忙：已入队，等投递边界（位次 1-based）
    Queued(usize),
    /// 空闲：已起一轮（这条随本轮带上）
    Started(RunHandle),
    /// 同一 request_id 的那一轮正在跑：不入队、不起轮。重试方订阅本 agent
    /// 的事件流即可收到那一轮的结果
    InFlight,
    /// 同一 request_id 的那一轮已经处理完：不入队、不起轮
    AlreadyProcessed,
}

/// AgentRuntime 的执行依赖——起 loop 需要的外部资源（构造时注入）。
/// 主/子同型，run 复用；差异只在出生时的身份/能力/输出端
#[derive(Clone)]
pub struct RuntimeDeps {
    pub models: Arc<RwLock<ModelRegistry>>,
    pub tools: Arc<ToolRegistry>,
    pub context_limits: Arc<RwLock<ContextLimits>>,
    pub execution: Arc<ExecutionResources>,
    pub hooks: Arc<RwLock<HookEngine>>,
    /// 工具产物的存储出口（落盘不在内核：存哪、存不存由业务实现决定）
    pub artifact_store: Arc<dyn crate::agent::tools::ArtifactStore>,
    /// 编辑快照的存储出口（本轮首次编辑时开点、同文件存一次）
    pub edit_snapshots: Arc<dyn crate::agent::tools::EditSnapshotStore>,
    pub stats: Arc<AgentStats>,
    /// 事件出口（主 agent 用会话的，子 agent 用自己新建的）
    pub sink: Arc<dyn EventSink>,
    /// 内部视图 → 模型输入的投影（system 与 messages 怎么拼由它决定）
    pub projector: Arc<dyn ContextProject>,
    /// 压缩出口：触发、压不动通知、超窗恢复都在实现里
    pub transform: Arc<dyn ContextTransform>,
    /// 每步的工具名单（业务装配：哪些工具给哪个 agent 由实现决定）
    pub surface: Arc<dyn crate::agent::tools::ToolSurface>,
    /// 模型可见文案的出口——内核里唯一的家：换档只改这一处，一个 agent 只有一套
    /// 文案。装配域的 ContextManager 与作业域的 BackgroundRegistry 都拿这一份 Arc 的
    /// 克隆（构造时从 deps 取），不各自另找来源，免得某处忘了同步
    pub prompt: Arc<dyn crate::agent::prompt_text::PromptText>,
    /// 环境探针：环境块与文件夹说明书要的「文件夹是什么样」从哪来。
    /// 采集动作（找仓库根、跑 git、缓存多久）是业务对本机的约定，内核不起进程
    pub probe: Arc<dyn crate::agent::context::EnvironmentProbe>,
    /// 产品自己的配置文件名（含密钥那类）：危险路径判定与通用名单同等对待。
    /// 内核不认识配置文件叫什么，装配时交进来
    pub sensitive_files: Vec<String>,
    /// 消息历史回调（主/子都写自己的 agent_messages）
    pub persist_fn: PersistFn,
    /// 待处理输入队列回调；不进入对话历史。
    pub input_persist_fn: InputPersistFn,
    /// 按 agent id 查询追加历史，供 history_search 使用。
    pub history: Arc<dyn HistoryQuerySource>,
}

/// 实际执行或持久维护操作的会话读租约，同时计入会话的 active work。
pub struct WorkLease {
    guard: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
    active_work: Arc<std::sync::atomic::AtomicUsize>,
}

impl WorkLease {
    pub fn new(
        guard: tokio::sync::OwnedRwLockReadGuard<()>,
        active_work: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        active_work.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self {
            guard: Some(guard),
            active_work,
        }
    }
}

impl Drop for WorkLease {
    fn drop(&mut self) {
        drop(self.guard.take());
        self.active_work
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// 已启动的一轮执行。可被 cancel / release 同时等待。
#[derive(Debug, Clone)]
pub struct RunHandle {
    done: tokio::sync::watch::Receiver<bool>,
}

impl RunHandle {
    /// 这一轮是否已经收尾（非阻塞）。空闲休眠扫描用它筛候选：等待语义会把
    /// 整轮扫描钉在第一个候选上，而 run 句柄在正常收尾后不会从成员表清掉
    pub fn is_done(&self) -> bool {
        *self.done.borrow()
    }

    pub async fn wait(mut self) {
        if *self.done.borrow() {
            return;
        }
        let _ = self.done.changed().await;
    }
}

/// 已准备好的 Run。到这里所有 await 都已完成；spawn 是纯同步提交点。
pub struct PreparedRun {
    runtime: Arc<Mutex<AgentRuntime>>,
    loop_runner: AgentLoop,
    scope_id: String,
    generation: u64,
    cancellation_probe: CancellationToken,
    on_done: Option<DoneCallback>,
    work_lease: Option<WorkLease>,
}

impl PreparedRun {
    pub fn spawn(self) -> RunHandle {
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();
        let run = self.spawn_after(start_rx);
        let _ = start_tx.send(());
        run
    }

    pub fn spawn_after(self, start: tokio::sync::oneshot::Receiver<()>) -> RunHandle {
        let Self {
            runtime,
            loop_runner,
            scope_id,
            generation,
            cancellation_probe,
            on_done,
            work_lease,
        } = self;
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            let _ = start.await;
            // 执行任务先接管读租约，再开始 loop。回调也在租约内执行：
            // destroy 必须等子 agent 的待机/失败落库与通知发出后才能删除事实。
            let mut work_lease = work_lease;
            let mut result = loop_runner.run().await.map_err(|error| error.to_string());
            if result.is_ok() && cancellation_probe.is_cancelled() {
                result = Err("Run 已取消".to_string());
            }
            {
                let mut rt = runtime.lock().await;
                // 收尾只在非终态时归位 Idle：循环里已写入的 Error / Settled
                // 是这一轮的真实结局，无条件覆盖等于抹掉（取消与完成共用
                // Settled——是否被取消由 RunEnded 的 outcome 记录，不靠状态
                // 枚举再分一格）。终态由快照/事件面消费，判忙走 is_busy
                if rt.run_generation == generation
                    && !matches!(rt.state, AgentRunState::Error | AgentRunState::Settled)
                {
                    rt.set_state(AgentRunState::Idle);
                }
            }
            if let Some(cb) = &on_done {
                cb(RunCompletion {
                    generation,
                    result: result.clone(),
                })
                .await;
            }
            // 一轮结束后的队列契约：仍排着的条目由新一轮接力投递。循环内的
            // 排干点只覆盖「正常收尾」——中断/出错在到达它之前就退出了，曾
            // 因此让「等本轮结束」的消息永远滞留（实拍「中断后队列里总有一
            // 条消息不发」）。正常收尾时队列已空，这里是空操作；会话关闭时
            // 不动队列（行未销账，重装载会重投）
            {
                let mut rt = runtime.lock().await;
                if !rt.is_busy() && !rt.pending.is_empty() && !rt.scope_cancel.is_cancelled() {
                    // 起轮前置（提档 / 换令牌）与投递空闲分支同一份：
                    // 新的一轮把积压条目当作本轮输入，第一步边界即投递
                    AgentRuntime::begin_turn_locked(&mut rt, None);
                    let prepared = AgentRuntime::prepare_run_locked(
                        &rt,
                        runtime.clone(),
                        scope_id,
                        on_done,
                        work_lease.take(),
                    );
                    prepared.spawn();
                }
            }
            let _ = done_tx.send(true);
        });
        RunHandle { done: done_rx }
    }
}

/// 一轮 Run 的退出结果与代数。代数让迟到的旧轮回调无法覆盖已经接上的
/// 新一轮。
pub struct RunCompletion {
    pub generation: u64,
    pub result: Result<(), String>,
}

/// loop 跑完后的回调（子 agent 用它回待机；主 agent 无）。
/// RunCompletion.result：Ok = 正常完成，Err = 失败或执行被取消。
pub type DoneCallback = Arc<
    dyn Fn(RunCompletion) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// 执行实体（主/子 agent 同型；每个活跃 agent 一个实例）
///
/// 权限差异不靠新标识：工具筛选策略走 config.allowed_tools，不写主历史走
/// persist_fn。
pub struct AgentRuntime {
    /// 会话内唯一身份：主 agent 恒为 "main"，子 agent 派发时分配
    pub id: String,
    /// 主/子角色：谁能收用户输入、谁能派发的判据；树状约束的执法依据
    pub kind: AgentKind,
    /// 派发者 id：子 agent 记主 agent，主 agent 恒 None；结果交回靠它
    pub parent: Option<String>,
    pub config: AgentConfig,
    pub permission: Arc<Mutex<PermissionEngine>>,
    /// 上下文管理器（per-agent；独立锁——assemble 含 provider 长 await，
    /// 组装期间审批/去重等运行时操作不被阻塞）
    pub context_manager: Arc<Mutex<ContextManager>>,
    pub state: AgentRunState,
    /// 当前等待用户处理的交互（审批或提问）
    pub pending_interaction: Option<PendingInteraction>,
    /// 待投递队列（忙时投递）：一条队列，条目自带投递时机。
    /// 排队与投递各自落账（InputQueued / InputClaimed），崩溃恢复靠重放
    pub pending: VecDeque<PendingMessage>,
    /// 当前轮的取消令牌（每轮 start 时替换；abort 只取消当前轮）
    pub cancel: CancellationToken,
    /// 作用域级生命周期令牌：后台维护任务（后台压缩等）挂它。与 cancel 的
    /// 分工——轮级 abort 不取消维护任务（已发出的请求跑完不浪费），
    /// 业务销毁整个作用域才 cancel
    pub scope_cancel: CancellationToken,
    /// 执行资源（起 loop 用）
    deps: RuntimeDeps,
    active_request_id: Option<String>,
    recent_request_ids: VecDeque<String>,
    /// 执行代数：每次「起一轮执行」加一。迟到的收尾（上一轮的执行结束
    /// 回调）只清自己那代的状态——不加区分会盖掉新一轮刚置的 Running，
    /// busy 门失效、两轮执行并发写同一份消息历史
    pub run_generation: u64,
    /// 当前子 Agent Run 是否已通过 send_to_main 联系主 Agent；新 Run 开始时重置。
    sent_to_main_this_run: bool,
}

impl AgentRuntime {
    /// 主 agent 构造。global_policy 是全局默认的 context 策略（wem.json
    /// [agent].context_policy），会话覆盖（config.context_policy）优先于它。
    /// initial_context 是恢复场景的重放产物（新建场景传空）。
    /// scope_cancel 是作用域级令牌（业务持有原件，这里持 clone）
    ///
    /// 权限引擎在这里出生，也在这里定下归属：会话里只有这一份实例，子 agent
    /// 出生时由调用方把同一个 Arc 传进 new_sub / from_checkpoint。让子 agent
    /// 自己新造一个引擎，审批沉淀的 AllowAlways / DenyAlways 就留在副本上，
    /// 主 agent 再也看不到
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: AgentConfig,
        global_policy: &ContextPolicy,
        initial_context: Vec<LedgerMessage>,
        scope_cancel: CancellationToken,
        deps: RuntimeDeps,
    ) -> Self {
        let permission = Arc::new(Mutex::new(PermissionEngine::new(
            &config.working_dir,
            deps.sensitive_files.clone(),
        )));
        Self::new_for_kind(
            AgentKind::Main,
            "main".to_string(),
            None,
            config,
            permission,
            global_policy,
            initial_context,
            scope_cancel,
            deps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_for_kind(
        kind: AgentKind,
        id: String,
        parent: Option<String>,
        config: AgentConfig,
        permission: Arc<Mutex<PermissionEngine>>,
        global_policy: &ContextPolicy,
        initial_context: Vec<LedgerMessage>,
        scope_cancel: CancellationToken,
        deps: RuntimeDeps,
    ) -> Self {
        let policy = config
            .context_policy
            .clone()
            .unwrap_or_else(|| global_policy.clone());
        let model_window = {
            let registry = deps.models.read().unwrap_or_else(|e| e.into_inner());
            registry.resolve_window(&config.model).1
        };
        let context_budget = {
            let limits = deps
                .context_limits
                .read()
                .unwrap_or_else(|e| e.into_inner());
            effective_context_budget(kind, model_window, &limits)
        };
        let mut cm = ContextManager::with_max(
            policy,
            context_budget,
            deps.prompt.clone(),
            deps.probe.clone(),
        );
        cm.set_messages(initial_context);
        let context_manager = Arc::new(Mutex::new(cm));
        Self::from_parts(
            kind,
            id,
            parent,
            config,
            permission,
            context_manager,
            scope_cancel,
            deps,
        )
    }

    /// 全字段直构点：出生（new / new_sub）与快照恢复（checkpoint.rs 的
    /// from_checkpoint）共用——差异只在各自备好的成品件（permission /
    /// context_manager），字段清单只此一份
    // 参数就是字段清单本身（构造器语义），不是流程入参——拆成结构体
    // 只是把同一份清单挪个名字，反而离「一处直构」的设计更远
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        kind: AgentKind,
        id: String,
        parent: Option<String>,
        config: AgentConfig,
        permission: Arc<Mutex<PermissionEngine>>,
        context_manager: Arc<Mutex<ContextManager>>,
        scope_cancel: CancellationToken,
        deps: RuntimeDeps,
    ) -> Self {
        // 轮级令牌是作用域令牌的子令牌：销毁作用域取消 scope_cancel 时，
        // 即使关闭竞态里刚好又起了一轮，新 Run 也会立即被同一信号取消。
        // 子令牌仍可被 abort 单独取消，不影响兄弟轮次或后续轮次。
        let cancel = scope_cancel.child_token();
        Self {
            id,
            kind,
            parent,
            config,
            permission,
            context_manager,
            state: AgentRunState::Idle,
            pending_interaction: None,
            pending: VecDeque::new(),
            cancel,
            scope_cancel,
            deps,
            active_request_id: None,
            recent_request_ids: VecDeque::new(),
            run_generation: 0,
            sent_to_main_this_run: false,
        }
    }

    /// 子 agent 构造（派发出生）：id 分配、parent 记启动者、
    /// initial_context = 任务指令（fork 出生走快照，同用此构造——差异只在 initial_context）
    ///
    /// permission 必须由调用方交出（会话里恒为主 agent 的那一份）：子 agent 与
    /// 主 agent 共用权限引擎是构造前提，不是构造完再补的一步——先造一个自己的、
    /// 再被外部覆盖，等于给「两条出生路径权限语义一致」留了一条靠约定守的路
    #[allow(clippy::too_many_arguments)]
    pub fn new_sub(
        id: String,
        parent: String,
        config: AgentConfig,
        permission: Arc<Mutex<PermissionEngine>>,
        global_policy: &ContextPolicy,
        initial_context: Vec<LedgerMessage>,
        scope_cancel: CancellationToken,
        deps: RuntimeDeps,
    ) -> Self {
        Self::new_for_kind(
            AgentKind::Sub,
            id,
            Some(parent),
            config,
            permission,
            global_policy,
            initial_context,
            scope_cancel,
            deps,
        )
    }

    /// 准备一轮执行所需数据。准备阶段不修改状态、不创建任务；调用方完成
    /// 成员与持久登记后再同步 spawn，让提交状态和任务存在之间没有取消点。
    pub async fn prepare_run(
        runtime: Arc<Mutex<Self>>,
        scope_id: String,
        on_done: Option<DoneCallback>,
        work_lease: Option<WorkLease>,
    ) -> PreparedRun {
        let rt = runtime.lock().await;
        Self::prepare_run_locked(&rt, runtime.clone(), scope_id, on_done, work_lease)
    }

    fn prepare_run_locked(
        rt: &AgentRuntime,
        runtime: Arc<Mutex<Self>>,
        scope_id: String,
        on_done: Option<DoneCallback>,
        work_lease: Option<WorkLease>,
    ) -> PreparedRun {
        let agent_id = match rt.kind {
            AgentKind::Main => None,
            AgentKind::Sub => Some(rt.id.clone()),
        };
        // 执行门是轮级对象：每轮新造一份，带本轮的取消令牌与一份新的编辑快照点
        let tool_runner: Arc<dyn ToolRunner> = Arc::new(ToolGate::new(
            rt.deps.clone(),
            runtime.clone(),
            rt.permission.clone(),
            rt.context_manager.clone(),
            rt.cancel.clone(),
            agent_id.clone(),
        ));
        let loop_runner = AgentLoop::new(
            scope_id.clone(),
            agent_id,
            rt.deps.clone(),
            rt.cancel.clone(),
            rt.context_manager.clone(),
            tool_runner,
            runtime.clone(),
        );
        PreparedRun {
            runtime,
            loop_runner,
            scope_id,
            generation: rt.run_generation,
            cancellation_probe: rt.cancel.clone(),
            on_done,
            work_lease,
        }
    }

    /// 起一轮的公共前置：把积压条目提前到「并入本轮」、置运行态、记账、
    /// 换新取消令牌。两条起轮路径共用——投递的空闲分支（带着新消息起轮）
    /// 与队列续跑（异常出口后由新一轮接力投递积压条目）。分开写两份必漂移：
    /// 少换令牌这一句，abort 过的会话下一轮起步即退出
    fn begin_turn_locked(rt: &mut Self, request_id: Option<String>) {
        rt.promote_all_to_next_step();
        rt.set_state(AgentRunState::Running);
        rt.run_generation += 1;
        rt.sent_to_main_this_run = false;
        // 幂等对账键（只用户消息有）：忙时入队不碰它，起轮才记
        rt.begin_request(request_id);
        rt.cancel = rt.scope_cancel.child_token();
    }

    pub fn set_state(&mut self, state: AgentRunState) {
        self.state = state;
    }

    /// 忙闲的唯一判据：会话侧所有「空闲门」（压缩 / 清空 / 回退 / 卸载 /
    /// 休眠扫描 / 投递模式的 FollowUp vs Steer）都必须用它，不允许各自
    /// 比较 state 枚举——终态保护后主 agent 完成停在 Settled，按
    /// state == Idle 判空闲的门会永久拒绝（/compact /clear /rewind /unload
    /// 对跑过的会话会全部失效）
    pub fn is_busy(&self) -> bool {
        matches!(
            self.state,
            AgentRunState::Running | AgentRunState::WaitingForUser
        )
    }

    /// 可以动手收走它了：没有在跑的轮次、没有排队输入、没有在等用户。
    /// 会话的休眠扫描与冷卸载门都读这一处——两处各写一遍这三个条件，
    /// 日后加一个「待办」来源就会一边漏
    pub fn is_quiescent(&self) -> bool {
        !self.is_busy() && self.pending.is_empty() && self.pending_interaction.is_none()
    }

    pub fn mark_sent_to_main(&mut self) {
        self.sent_to_main_this_run = true;
    }

    pub fn sent_to_main_this_run(&self) -> bool {
        self.sent_to_main_this_run
    }

    /// 唯一入口：收下一条待投递的消息。先入队，再看自身状态——
    /// 空闲就把它（连同队列积压）随新一轮带上；忙就挂着，等投递边界。
    ///
    /// 判忙闲在这里、不在调用方：调用方（会话）只管校验与路由。
    /// 入队与投递各自落账（InputQueued / InputClaimed），崩溃恢复靠重放。
    ///
    /// 幂等（只用户消息带 request_id）也在这里判：判定与入队必须同在一把锁
    /// 内。调用方若先在外面查一遍「这个 request_id 处理过没有」、再进来入队，
    /// 两步之间能插进另一条同 request_id 的投递——两边都通过检查，同一条用户
    /// 消息入队两遍（上下文里两份，收尾后还能再起一轮）。
    pub async fn deliver(
        runtime: &Arc<Mutex<Self>>,
        scope_id: &str,
        delivery: Delivery,
    ) -> Result<Delivered, String> {
        let Delivery {
            message,
            source,
            mode,
            request_id,
            on_done,
            run_lease,
            wake,
        } = delivery;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let text = message.text_content().unwrap_or_default().to_string();
        let (start, position) = {
            let mut rt = runtime.lock().await;
            // 幂等：同一 request_id 只要还在这台 runtime 的账上（正在跑 / 已
            // 处理完）就到此为止，不再入队
            if let Some(request_id) = request_id.as_deref() {
                if rt.is_request_processed(request_id) {
                    return Ok(Delivered::AlreadyProcessed);
                }
                if rt.active_request_id() == Some(request_id) {
                    return Ok(Delivered::InFlight);
                }
            }
            (rt.deps.input_persist_fn)(InputCommand::Enqueue {
                id: id.clone(),
                delivery: mode,
                message: message.clone(),
            })?;
            let position = rt.enqueue(mode, id.clone(), message.clone(), source.clone());
            // 广播放在同一把锁内：入队事件必须先于后续 claim 事件到达
            // （起轮分支的 claim 发生在 spawn 的任务里，仍在此之后）
            rt.deps
                .sink
                .emit(AgentUpdate::InputQueued {
                    id,
                    text,
                    source,
                    delivery: mode,
                })
                .await;
            let start = if !rt.is_busy() && wake {
                // 空闲：队列里积压的条目比这条更早，一起提前到本轮
                // 幂等对账键（只用户消息有）：忙时入队不碰它，
                // 起轮才记——「正在处理的请求」是轮一级的事实
                Self::begin_turn_locked(&mut rt, request_id);
                let prepared = Self::prepare_run_locked(
                    &rt,
                    runtime.clone(),
                    scope_id.to_string(),
                    on_done,
                    run_lease,
                );
                Some(prepared.spawn())
            } else {
                None
            };
            (start, position)
        };

        match start {
            Some(run) => Ok(Delivered::Started(run)),
            None => Ok(Delivered::Queued(position)),
        }
    }

    /// 收下一条待投递的消息：入队，返回排队位次（1-based；「已排队：第 N 位」提示用）
    pub fn enqueue(
        &mut self,
        timing: DeliveryTiming,
        id: String,
        message: crate::agent::ledger::LedgerMessage,
        source: crate::agent::inbox::InboundSource,
    ) -> usize {
        // 按来源优先级插入，同级保序（FIFO）。用户输入不会被机器事件
        // 甩到后面，也不必等它们先清空——同一边界内只是先后顺序
        let at = self
            .pending
            .iter()
            .position(|p| p.source.priority() > source.priority())
            .unwrap_or(self.pending.len());
        self.pending.insert(
            at,
            PendingMessage {
                id,
                message,
                timing,
                source,
            },
        );
        at + 1
    }

    pub fn dequeue(&mut self, id: &str) -> Option<PendingMessage> {
        let pos = self.pending.iter().position(|x| x.id == id)?;
        self.pending.remove(pos)
    }

    /// 取走「并入当前轮」的条目（step 边界；其余保持原序留在队列）
    pub fn claim_next_step(&mut self) -> Vec<PendingMessage> {
        self.claim_if(|t| t == DeliveryTiming::NextStep)
    }

    /// 取走全部待投递条目（本轮终止判定用；非空则不结算、续跑）。
    /// 两个档位一起取：模型已给出最终回答时，「并入当前轮」的条目若没赶上
    /// 最后一个 step 边界，同样代表用户要接着说——不兜底就会滞留到下次发送
    pub fn drain_pending(&mut self) -> Vec<PendingMessage> {
        self.pending.drain(..).collect()
    }

    /// 按档位取件：命中的按序取走，其余保持原序留下
    fn claim_if(&mut self, take: impl Fn(DeliveryTiming) -> bool) -> Vec<PendingMessage> {
        let mut taken = Vec::new();
        let mut rest = VecDeque::new();
        for item in self.pending.drain(..) {
            if take(item.timing) {
                taken.push(item)
            } else {
                rest.push_back(item)
            }
        }
        self.pending = rest;
        taken
    }

    /// 空闲起新轮前调用：把队列里积压的条目全部提前到「下一个 step 边界」——
    /// 它们比刚进来的这条更早，随本轮一起被消费（abort 保留的条目据此
    /// 在下次显式 send 时按序生效）
    pub fn promote_all_to_next_step(&mut self) {
        for item in self.pending.iter_mut() {
            item.timing = DeliveryTiming::NextStep;
        }
    }

    pub fn begin_request(&mut self, request_id: Option<String>) {
        self.active_request_id = request_id;
    }
    pub fn active_request_id(&self) -> Option<&str> {
        self.active_request_id.as_deref()
    }

    pub fn is_request_processed(&self, request_id: &str) -> bool {
        self.recent_request_ids.iter().any(|id| id == request_id)
    }

    pub fn finish_request(&mut self) {
        let Some(request_id) = self.active_request_id.take() else {
            return;
        };
        if self.recent_request_ids.iter().any(|id| id == &request_id) {
            return;
        };
        self.recent_request_ids.push_back(request_id);
        while self.recent_request_ids.len() > MAX_RECENT_REQUEST_IDS {
            self.recent_request_ids.pop_front();
        }
    }
}

// ─── 待投递队列 ───

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::context::ContextProjector;
    use crate::agent::event_stream::AgentEventStream;
    use crate::agent::tools::{HistoryQuery, HistorySearchHit};
    use crate::tests::NoCompaction;

    /// 空历史源：队列测试不查历史，它只为凑齐 RuntimeDeps
    struct NoHistory;

    impl HistoryQuerySource for NoHistory {
        fn search(&self, _query: HistoryQuery) -> Result<Vec<HistorySearchHit>, String> {
            Ok(Vec::new())
        }
    }

    /// 最小 runtime：deps 全用空实现。取件只读 self.pending、不碰 deps，
    /// 所以不必真起 provider / 工具安装 / 执行服务
    fn test_runtime() -> AgentRuntime {
        let deps = RuntimeDeps {
            models: Arc::new(RwLock::new(ModelRegistry::empty())),
            probe: Arc::new(crate::tests::TestProbe),
            sensitive_files: Vec::new(),
            tools: Arc::new(ToolRegistry::new()),
            context_limits: Arc::new(RwLock::new(ContextLimits::default())),
            execution: Arc::new(ExecutionResources::new_for_test()),
            hooks: Arc::new(RwLock::new(HookEngine::new(vec![]))),
            artifact_store: Arc::new(crate::tests::TestArtifactStore),
            edit_snapshots: Arc::new(crate::tests::TestEditSnapshots),
            stats: Arc::new(AgentStats::new()),
            sink: Arc::new(AgentEventStream::new("test-session", "main")),
            projector: Arc::new(ContextProjector),
            transform: Arc::new(NoCompaction),
            surface: Arc::new(crate::tests::AllToolsSurface),
            prompt: Arc::new(crate::tests::TestPrompt::default()),
            persist_fn: Arc::new(|_| Ok(())),
            input_persist_fn: Arc::new(|_| Ok(())),
            history: Arc::new(NoHistory),
        };
        AgentRuntime::new(
            AgentConfig::default(),
            &ContextPolicy::default(),
            Vec::new(),
            CancellationToken::new(),
            deps,
        )
    }

    fn push(rt: &mut AgentRuntime, id: &str, timing: DeliveryTiming) {
        rt.enqueue(
            timing,
            id.to_string(),
            LedgerMessage::user(id),
            crate::agent::inbox::InboundSource::User,
        );
    }

    fn ids(items: &[PendingMessage]) -> Vec<&str> {
        items.iter().map(|item| item.id.as_str()).collect()
    }

    /// step 边界只取「并入当前轮」的：命中按入队序取走，「等本轮结束」原序留着
    #[test]
    fn claim_next_step_takes_steer_entries_in_order_and_leaves_follow_ups() {
        let mut rt = test_runtime();
        push(&mut rt, "a", DeliveryTiming::NextTurn);
        push(&mut rt, "b", DeliveryTiming::NextStep);
        push(&mut rt, "c", DeliveryTiming::NextTurn);
        push(&mut rt, "d", DeliveryTiming::NextStep);

        let claimed = rt.claim_next_step();
        assert_eq!(ids(&claimed), vec!["b", "d"], "steer 按入队序取走");
        assert_eq!(
            claimed[0].message.text_content(),
            Some("b"),
            "取走的是完整消息"
        );

        let left = rt
            .pending
            .iter()
            .map(|item| (item.id.as_str(), item.timing))
            .collect::<Vec<_>>();
        assert_eq!(
            left,
            vec![
                ("a", DeliveryTiming::NextTurn),
                ("c", DeliveryTiming::NextTurn)
            ],
            "followUp 原序留下且档位不变"
        );

        // 只剩「等本轮结束」时 step 边界无事可做：空取也不许动队列
        assert!(rt.claim_next_step().is_empty(), "没有 steer 就不取");
        assert_eq!(rt.pending.len(), 2, "空取不动队列");
    }

    /// 终止判定两档一起取：收尾窗口里没赶上 step 边界的 steer 也要一起带走
    #[test]
    fn drain_pending_takes_both_tiers_in_order_then_empties() {
        let mut rt = test_runtime();
        push(&mut rt, "a", DeliveryTiming::NextStep);
        push(&mut rt, "b", DeliveryTiming::NextTurn);
        push(&mut rt, "c", DeliveryTiming::NextStep);

        let drained = rt.drain_pending();
        assert_eq!(
            ids(&drained),
            vec!["a", "b", "c"],
            "两档混排按入队序一次取尽"
        );
        assert!(rt.pending.is_empty(), "取完队列清空");
        assert!(rt.drain_pending().is_empty(), "再取为空");
    }
    /// 队列按来源优先级插入、同级保序：任务完成与定时唤醒排在用户输入之前
    ///（它们是模型正在等的答案），同类之间保持先来先到
    #[test]
    fn enqueue_orders_by_source_priority() {
        use crate::agent::inbox::InboundSource;
        fn put(rt: &mut AgentRuntime, id: &str, source: InboundSource) {
            rt.enqueue(
                DeliveryTiming::NextStep,
                id.to_string(),
                LedgerMessage::user(id),
                source,
            );
        }
        let mut rt = test_runtime();
        put(&mut rt, "user-1", InboundSource::User);
        put(&mut rt, "task-1", InboundSource::Task { id: "t1".into() });
        put(&mut rt, "user-2", InboundSource::User);
        put(&mut rt, "timer-1", InboundSource::Timer);

        let order: Vec<String> = rt.claim_next_step().into_iter().map(|p| p.id).collect();
        assert_eq!(
            order,
            vec!["task-1", "timer-1", "user-1", "user-2"],
            "机器事件在前（同类保序），用户输入在后（同类保序）"
        );
    }

    /// 幂等判定与入队在同一把锁里：同一 request_id 正在跑 / 已跑完，都不再入队。
    /// 忙态由测试直接置上——真起一轮要 provider 与工具执行，这里只验判定本身
    #[tokio::test]
    async fn deliver_dedups_the_same_request_id_in_the_enqueue_critical_section() {
        use crate::agent::inbox::{DeliveryTiming, InboundSource};

        let delivery = |text: &str, request_id: Option<&str>| Delivery {
            message: LedgerMessage::user(text),
            source: InboundSource::User,
            mode: DeliveryTiming::NextTurn,
            request_id: request_id.map(str::to_string),
            on_done: None,
            run_lease: None,
            wake: true,
        };
        let runtime = Arc::new(Mutex::new(test_runtime()));
        {
            let mut rt = runtime.lock().await;
            // 忙：deliver 只入队、不起轮，测试不必准备 provider
            rt.set_state(AgentRunState::Running);
            rt.begin_request(Some("req-1".to_string()));
        }

        let in_flight =
            AgentRuntime::deliver(&runtime, "test-session", delivery("dup", Some("req-1")))
                .await
                .expect("重复投递不算传输错误");
        assert!(
            matches!(in_flight, Delivered::InFlight),
            "同一 request_id 正在跑：拒绝再入队"
        );

        {
            let mut rt = runtime.lock().await;
            rt.finish_request();
            rt.set_state(AgentRunState::Running);
        }
        let processed =
            AgentRuntime::deliver(&runtime, "test-session", delivery("dup", Some("req-1")))
                .await
                .expect("重复投递不算传输错误");
        assert!(
            matches!(processed, Delivered::AlreadyProcessed),
            "同一 request_id 已处理完：拒绝再入队"
        );
        assert!(
            runtime.lock().await.pending.is_empty(),
            "两次重复投递都不许进队列（否则上下文里会有两份）"
        );

        // 别的 request_id 不受影响：正常入队（幂等只认自己的键，不封整个队列）
        let other =
            AgentRuntime::deliver(&runtime, "test-session", delivery("next", Some("req-2")))
                .await
                .expect("不同 request_id 正常入队");
        assert!(matches!(other, Delivered::Queued(1)), "忙时入队，位次 1");
        assert_eq!(
            runtime.lock().await.pending.len(),
            1,
            "只有这条新消息在队列里"
        );
    }
}
