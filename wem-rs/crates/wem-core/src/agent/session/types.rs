//! Agent 配置与辅助类型
//!
//! AgentConfig 已改名 AgentConfig —— 它描述的是 agent 的能力（模型/工具/工作目录），
//! 不是 session 的属性。session 是纯对话历史，没有「配置」。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Agent 配置（描述「干活的人」的能力：用什么模型、哪些工具、在哪个目录工作）
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub model: String,
    pub temperature: f32,
    pub max_context_tokens: Option<u32>,
    pub allowed_tools: Vec<String>,
    pub system_prompt_override: Option<String>,
    pub working_dir: PathBuf,
}

impl Default for AgentConfig {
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
    /// 工作空间路径（None = 全局 session）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// 父 session ID（子 agent 场景）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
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

/// 等待用户审批的工具调用（oneshot channel 将决定传回 AgentLoop）
pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub tx: tokio::sync::oneshot::Sender<crate::agent::permission::ApprovalDecision>,
}
