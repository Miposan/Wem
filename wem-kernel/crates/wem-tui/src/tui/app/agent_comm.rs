//! AgentComm — Agent 通信状态（WS client/session/event/pending）
//!
//! 持有 daemon 连接、当前 session、event receiver、以及所有 pending 标记
//! （handle_key 是 sync，tick 异步消耗 pending）。

use std::sync::Arc;
use std::time::Instant;

use tokio::sync::broadcast;

use wem_core::agent::permission::{ApprovalDecision, PermissionMode};
use wem_core::agent::session::AgentEvent;

use crate::tui::daemon_api::DaemonApi;

/// 待审批的权限请求上下文（供 CLI 渲染 y/a/n 提示）
#[derive(Debug, Clone)]
pub struct PendingPermissionCtx {
    pub message: String,
    pub suggestions: Vec<wem_core::agent::permission::RuleUpdate>,
}

impl PendingPermissionCtx {
    /// 提取"始终允许"的建议规则
    pub fn allow_rule(&self) -> Option<wem_core::agent::permission::RuleValue> {
        use wem_core::agent::permission::{Behavior, RuleUpdate};
        for s in &self.suggestions {
            if let RuleUpdate::AddRules { behavior, rules, .. } = s {
                if *behavior == Behavior::Allow && !rules.is_empty() {
                    return Some(rules[0].clone());
                }
            }
        }
        None
    }
}

pub struct AgentComm {
    pub client: Arc<dyn DaemonApi>,
    pub models: Vec<String>,
    pub session_id: String,
    pub rx: Option<broadcast::Receiver<AgentEvent>>,
    pub permission_mode: PermissionMode,

    // pending（sync handle_key 设，async tick 消耗）
    pub pending_message: Option<String>,
    pub pending_approval: Option<ApprovalDecision>,
    pub pending_permission_ctx: Option<PendingPermissionCtx>,
    pub pending_model: Option<String>,
    pub cancel_started: Option<Instant>,
}

impl AgentComm {
    pub fn new(
        client: Arc<dyn DaemonApi>,
        models: Vec<String>,
        session_id: String,
    ) -> Self {
        Self {
            client,
            models,
            session_id,
            rx: None,
            permission_mode: PermissionMode::Bypass,
            pending_message: None,
            pending_approval: None,
            pending_permission_ctx: None,
            pending_model: None,
            cancel_started: None,
        }
    }
}
