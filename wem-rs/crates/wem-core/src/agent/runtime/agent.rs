//! AgentRuntime — 执行实体（「agent」在代码里的对应物）
//!
//! 数据侧的账本是 Session（历史可重放重建），执行侧的状态在这里：
//! config（能力）、permission（权限）、pending_approval（审批等待）、
//! cancel（当前轮的取消令牌）、输入队列与后台任务表（排队/fork 实施时加入，
//! 见 docs/agent-loop/02-Agent架构概览.md「执行实体」节）。
//! 寿命：主 agent 常驻会话；子 agent 任务级（派发出生、交回销毁）。
//! 取消令牌是「一轮 loop」的生命周期信号（CancellationToken 一次取消即永久
//! 生效），跟随当前轮走：每轮 start 时替换新令牌，abort 取消的只是当前轮，
//! 下一轮拿到全新令牌——与 state / active_request_id 同为「这一轮」的状态。

use std::collections::VecDeque;
use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::agent::context::ContextManager;
use crate::agent::permission::PermissionEngine;
use wem_protocol::context::{ContextPolicy, ViewedMessage};
use wem_protocol::event::AgentState;
use wem_protocol::session::{AgentConfig, UserContext};

const MAX_RECENT_REQUEST_IDS: usize = 128;

/// 等待用户审批的工具调用（运行时状态，oneshot channel 将决定传回 AgentLoop）
pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub tx: tokio::sync::oneshot::Sender<wem_protocol::permission::ApprovalDecision>,
}

/// agent 角色：一个 session 恒有一个 Main（唯一收用户输入、能派发），
/// Sub 由 Main 派发且不能再派（树状不生图，Sub 数值上不会再出现第三态）
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Main,
    Sub,
}

/// 子 agent 的运行期句柄（主 agent 注册表的条目）。
/// 子 agent 池语义：持久执行体，待机（Idle）/ 运行（Running）/ 休眠
/// （Hibernated）三态。真休眠 = runtime 对象销毁（None），状态只留在
/// checkpoint + agent_events 消息流；唤醒时重新实例化。context_manager
/// 不单列——它是 runtime 的字段，runtime 销毁它也销毁
pub struct SubAgentEntry {
    /// 休眠时为 None（runtime 已销毁，唤醒时从 checkpoint 重建）
    pub runtime: Option<Arc<Mutex<AgentRuntime>>>,
    /// 任务摘要（list_agents / roster 展示）
    pub summary: String,
    /// 运行态：Idle（待机）/ Running（运行）/ Hibernated（休眠）
    pub status: AgentState,
    /// 最近活跃时刻（空闲超时休眠判断用）
    pub last_active: std::time::Instant,
}

/// 执行实体（主/子 agent 同型；每个活跃 agent 一个实例）
///
/// 权限差异不靠新标识：受限工具集走 config.allowed_tools，
/// 不写主历史走输出端配置。设计详见 docs/agent-loop/02-Agent架构概览.md「执行实体」节。
pub struct AgentRuntime {
    /// 会话内唯一身份：主 agent 恒为 "main"，子 agent 派发时分配
    pub id: String,
    /// 主/子角色：谁能收用户输入、谁能派发的判据；树状约束的执法依据
    pub kind: AgentKind,
    /// 派发者 id：子 agent 记主 agent，主 agent 恒 None；结果交回靠它
    pub parent: Option<String>,
    /// 绑定的 session ID
    pub session_id: String,
    /// Agent 能力配置
    pub config: AgentConfig,
    /// 权限引擎
    pub permission: Arc<Mutex<PermissionEngine>>,
    /// 上下文管理器（per-agent；独立锁——assemble 含 provider 长 await，
    /// 组装期间审批/去重等运行时操作不被阻塞）
    pub context_manager: Arc<Mutex<ContextManager>>,
    /// 用户上下文
    pub user_context: UserContext,
    /// 当前运行状态
    pub state: AgentState,
    /// 当前等待审批的工具调用
    pub pending_approval: Option<PendingApproval>,
    /// 当前轮的取消令牌（每轮 start 时替换；abort 只取消当前轮）
    pub cancel: CancellationToken,
    /// 会话级生命周期令牌：后台维护任务（后台压缩等）挂它。与 cancel 的
    /// 分工——轮级 abort 不取消维护任务（已发出的请求跑完不浪费），
    /// 会话销毁（destroy）才 cancel
    pub session_cancel: CancellationToken,
    /// 派生出的子 agent 注册表（主 agent 用；子 agent 恒空——它不能再派）。
    /// 归属主 agent：parent 指向、派发权、生命周期全挂它名下。
    /// Arc<DashMap>：锁主 runtime 只为 clone 句柄（极短），
    /// 后续读写走 DashMap 自身并发，不挤主 runtime 锁
    pub sub_agents: Arc<DashMap<String, SubAgentEntry>>,
    active_request_id: Option<String>,
    recent_request_ids: VecDeque<String>,
}

impl AgentRuntime {
    /// 主 agent 构造。global_policy 是全局默认的 context 策略（wem.json
    /// [agent].context_policy），会话覆盖（config.context_policy）优先于它。
    /// initial_context 是恢复场景的重放产物（新建场景传空）。
    /// session_cancel 是会话级令牌（Session 持有原件，这里持 clone）
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session_id: String,
        config: AgentConfig,
        global_policy: &ContextPolicy,
        initial_context: Vec<ViewedMessage>,
        session_cancel: CancellationToken,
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
            session_id,
            config,
            permission,
            context_manager,
            user_context: UserContext::default(),
            state: AgentState::Idle,
            pending_approval: None,
            cancel: CancellationToken::new(),
            session_cancel,
            sub_agents: Arc::new(DashMap::new()),
            active_request_id: None,
            recent_request_ids: VecDeque::new(),
        }
    }

    /// 子 agent 构造（派发出生）：id 分配、parent 记启动者、
    /// initial_context = 任务指令（fork 出生走快照，同用此构造——差异只在 initial_context）
    #[allow(clippy::too_many_arguments)]
    pub fn new_sub(
        id: String,
        parent: String,
        session_id: String,
        config: AgentConfig,
        global_policy: &ContextPolicy,
        initial_context: Vec<ViewedMessage>,
        session_cancel: CancellationToken,
    ) -> Self {
        let mut rt = Self::new(session_id, config, global_policy, initial_context, session_cancel);
        rt.id = id;
        rt.kind = AgentKind::Sub;
        rt.parent = Some(parent);
        rt
    }

    pub fn set_state(&mut self, state: AgentState) { self.state = state; }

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
