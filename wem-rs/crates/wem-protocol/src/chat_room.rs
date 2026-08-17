//! Room 协议 — 聊天室（群聊式任务容器）的客户端↔服务端契约
//!
//! ChatRoom 是围绕一个任务/话题的共享工作空间：用户 + 多个平级主 agent +
//! 各自从属的子 agent 共写一条 append-only 事件流。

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
    /// 上下文策略（None = 用全局默认；见 docs/context-manager.md）
    #[serde(default)]
    pub context_policy: Option<crate::context::ContextPolicy>,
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
            context_policy: None,
        }
    }
}

/// 聊天室成员种类（user 自己 / 平级主 agent / 从属子 agent）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantKind {
    User,
    Main,
    Sub,
}

impl ParticipantKind {
    /// 存储标识（room_participants.kind 列）
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Main => "main",
            Self::Sub => "sub",
        }
    }
}

/// 历史聊天室摘要（列表 / 恢复用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRoomSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub message_count: u64,
    /// 工作空间路径（None = 全局 room）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// 创建聊天室的请求（客户端发给服务端，可选字段覆盖默认 AgentConfig）
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CreateChatRoomRequest {
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub max_context_tokens: Option<u32>,
    pub system_prompt: Option<String>,
    pub working_dir: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
}

impl From<CreateChatRoomRequest> for AgentConfig {
    fn from(r: CreateChatRoomRequest) -> Self {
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

/// 前端传递的用户当前状态，注入到 system prompt
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_document_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_blocks: Option<Vec<BlockPreview>>,
    /// IDE 集成上下文（客户端采集的原始终端/编辑器状态文本，进环境层）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ide_context: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockPreview {
    pub id: String,
}
