//! AgentRuntime — agent 运行时状态（内存临时，对话结束可释放）
//!
//! 持有 config（能力）、permission（权限）、pending_approval（审批等待）等运行时状态。
//! 注意：cancel 和 event_tx 不在这里——它们是通信管道，放在 ActiveAgent 上直接访问。

use std::collections::VecDeque;
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::agent::permission::PermissionEngine;
use wem_protocol::event::SessionState;
use wem_protocol::chat_room::{AgentConfig, UserContext};

const MAX_RECENT_REQUEST_IDS: usize = 128;

/// 等待用户审批的工具调用（运行时状态，oneshot channel 将决定传回 AgentLoop）
pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub tx: tokio::sync::oneshot::Sender<wem_protocol::permission::ApprovalDecision>,
}

/// Agent 运行时状态（每个活跃 agent 一个实例）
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
