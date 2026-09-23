//! AgentComm — Agent 通信状态（WS client/session/event/pending）
//!
//! 持有 daemon 连接、当前 session、event receiver、以及所有 pending 标记
//! （handle_key 是 sync，tick 异步消耗 pending）。

use std::sync::Arc;
use std::time::Instant;

use tokio::sync::broadcast;

use wem_protocol::permission::ApprovalDecision;
use wem_protocol::event::AgentEvent;

use crate::daemon_api::DaemonApi;

/// 待审批的权限请求上下文（供 CLI 渲染 y/a/n 提示）
#[derive(Debug, Clone)]
pub struct PendingPermissionCtx {
    pub message: String,
    pub suggestions: Vec<wem_protocol::permission::RuleUpdate>,
}

impl PendingPermissionCtx {
    /// 提取"始终允许"的建议规则
    pub fn allow_rule(&self) -> Option<wem_protocol::permission::RuleValue> {
        use wem_protocol::permission::{Behavior, RuleUpdate};
        for s in &self.suggestions {
            if let RuleUpdate::AddRules { behavior, rules, .. } = s
                && *behavior == Behavior::Allow && !rules.is_empty() {
                    return Some(rules[0].clone());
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
    /// 子 agent 实时事件流（agent_id → 事件；App::new 订阅，常驻不失效）
    pub sub_rx: Option<broadcast::Receiver<(String, AgentEvent)>>,

    // pending（sync handle_key 设，async tick 消耗）
    pub pending_message: Option<String>,
    /// 回复进行中提交的消息（排队；当前回复结束的 Done 事件转入 pending 自动发出）
    pub queued_message: Option<String>,
    pub pending_approval: Option<ApprovalDecision>,
    pub pending_permission_ctx: Option<PendingPermissionCtx>,
    pub pending_model: Option<String>,
    pub cancel_started: Option<Instant>,
    /// request_id 发号序列（每条消息唯一——daemon 按它做幂等去重，
    /// 复用同一 id 会让第二条消息起全部被判重复拒绝）
    pub request_seq: u64,
    /// 连接失联起始时刻（loop 进行中断联超过阈值即放弃等待，防永久卡住）
    pub disconnected_since: Option<Instant>,
}

impl AgentComm {
    pub fn new(
        client: Arc<dyn DaemonApi>,
        models: Vec<String>,
        session_id: String,
    ) -> Self {
        // 子 agent 事件流一次性订阅（broadcast receiver 常驻，不随 loop 重建）
        let sub_rx = client.subscribe_sub_events();
        Self {
            client,
            models,
            session_id,
            rx: None,
            sub_rx: Some(sub_rx),
            pending_message: None,
            queued_message: None,
            pending_approval: None,
            pending_permission_ctx: None,
            pending_model: None,
            cancel_started: None,
            request_seq: 0,
            disconnected_since: None,
        }
    }
}
