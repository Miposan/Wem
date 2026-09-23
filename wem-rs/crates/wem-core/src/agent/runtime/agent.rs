//! AgentRuntime — 执行实体（「agent」在代码里的对应物）
//!
//! 数据侧的账本是 Session（历史可重放重建），执行侧的状态在这里：
//! config（能力）、permission（权限）、pending_approval（审批等待）、
//! cancel（当前轮的取消令牌）、输入队列与后台任务表（排队/fork 实施时加入，
//! 见 docs/agent-loop/02-loop.md「执行实体」节）。
//! 寿命：主 agent 常驻会话；子 agent 任务级（派发出生、交回销毁）。
//! 取消令牌是「一轮 loop」的生命周期信号（CancellationToken 一次取消即永久
//! 生效），跟随当前轮走：每轮 start 时替换新令牌，abort 取消的只是当前轮，
//! 下一轮拿到全新令牌——与 state / active_request_id 同为「这一轮」的状态。

use std::collections::VecDeque;
use std::sync::Arc;

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::agent::permission::PermissionEngine;
use wem_protocol::event::SessionState;
use wem_protocol::session::{AgentConfig, UserContext};

const MAX_RECENT_REQUEST_IDS: usize = 128;

/// 等待用户审批的工具调用（运行时状态，oneshot channel 将决定传回 AgentLoop）
pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub tx: tokio::sync::oneshot::Sender<wem_protocol::permission::ApprovalDecision>,
}

/// 执行实体（主/子 agent 同型；每个活跃 agent 一个实例）
pub struct AgentRuntime {
    /// 绑定的 session ID
    pub session_id: String,
    /// Agent 能力配置
    pub config: AgentConfig,
    /// 权限引擎
    pub permission: Arc<Mutex<PermissionEngine>>,
    /// 用户上下文
    pub user_context: UserContext,
    /// 当前运行状态
    pub state: SessionState,
    /// 当前等待审批的工具调用
    pub pending_approval: Option<PendingApproval>,
    /// 当前轮的取消令牌（每轮 start 时替换；abort 只取消当前轮）
    pub cancel: CancellationToken,
    active_request_id: Option<String>,
    recent_request_ids: VecDeque<String>,
}

impl AgentRuntime {
    pub fn new(session_id: String, config: AgentConfig) -> Self {
        let permission = Arc::new(Mutex::new(PermissionEngine::new(&config.working_dir)));
        Self {
            session_id,
            config,
            permission,
            user_context: UserContext::default(),
            state: SessionState::Idle,
            pending_approval: None,
            cancel: CancellationToken::new(),
            active_request_id: None,
            recent_request_ids: VecDeque::new(),
        }
    }

    pub fn set_state(&mut self, state: SessionState) { self.state = state; }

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
