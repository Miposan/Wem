//! Session 配置与辅助类型

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::agent::permission::ApprovalDecision;
use crate::agent::session::event::AgentEvent;

/// 会话配置
#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub model: String,
    pub temperature: f32,
    pub max_context_tokens: Option<u32>,
    pub allowed_tools: Vec<String>,
    pub system_prompt_override: Option<String>,
    pub working_dir: PathBuf,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            temperature: 0.3,
            max_context_tokens: None,
            allowed_tools: vec![],
            system_prompt_override: None,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }
}

/// 历史会话摘要（列表 / 恢复用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub message_count: u64,
}

/// 前端传递的用户当前状态，注入到 system prompt
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_document_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_blocks: Option<Vec<BlockPreview>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockPreview {
    pub id: String,
}

/// 等待用户审批的工具调用
pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub tx: tokio::sync::oneshot::Sender<ApprovalDecision>,
}

// PendingApproval 的 broadcast sender 类型别名（Session/Manager 共用）
pub type EventSender = broadcast::Sender<AgentEvent>;
