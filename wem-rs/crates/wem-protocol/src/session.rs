//! 会话协议 — 客户端创建会话、展示会话列表、传用户上下文所需的数据模型

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Agent 配置（描述「干活的人」的能力：模型/工具/工作目录）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub model: String,
    pub temperature: f32,
    pub max_context_tokens: Option<u32>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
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

/// 创建会话的请求（客户端发给服务端，可选字段覆盖默认 AgentConfig）
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CreateSessionRequest {
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub max_context_tokens: Option<u32>,
    pub system_prompt: Option<String>,
    pub working_dir: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
}

impl From<CreateSessionRequest> for AgentConfig {
    fn from(r: CreateSessionRequest) -> Self {
        let mut c = AgentConfig::default();
        if let Some(m) = r.model {
            c.model = m;
        }
        if let Some(t) = r.temperature {
            c.temperature = t;
        }
        if let Some(ctx) = r.max_context_tokens {
            c.max_context_tokens = Some(ctx);
        }
        if let Some(p) = r.system_prompt {
            c.system_prompt_override = if p.is_empty() { None } else { Some(p) };
        }
        if let Some(d) = r.working_dir {
            c.working_dir = PathBuf::from(d);
        }
        if let Some(t) = r.allowed_tools {
            c.allowed_tools = t;
        }
        c
    }
}
