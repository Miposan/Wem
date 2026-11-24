//! 等用户处理的审批和提问。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::event::UserQuestion;
use super::permission::{DecisionReason, RuleUpdate};

/// 等待用户审批的完整快照。协议层不携带 oneshot 回执通道。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PendingApprovalSnapshot {
    pub approval_id: String,
    pub tool_name: String,
    pub args: serde_json::Value,
    pub message: String,
    pub reason: DecisionReason,
    #[serde(default)]
    pub suggestions: Vec<RuleUpdate>,
}

/// 等待用户回答的完整快照。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PendingQuestionSnapshot {
    pub questions: Vec<UserQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub auto_resolution_ms: Option<u64>,
}
