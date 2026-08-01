//! Provider — LLM 接入层
//!
//! 定义统一的 Provider trait 和跨 Provider 共享的消息模型。
//!
//! ## 两种实现
//!
//! - `anthropic_compatible` — 对接 Anthropic Claude API（SDK 类型 + 手动 HTTP）
//! - `openai_compatible` — 对接 OpenAI Chat API（使用 async-openai SDK）
//!
//! ## 消息模型
//!
//! 统一的消息模型抽象了 Anthropic 和 OpenAI 的差异：
//! - `Message` 包含 role 和 content blocks
//! - `ContentBlock` 支持三种类型：Text、ToolUse、ToolResult
//! - Provider 实现负责将内部模型转换为目标 API 的格式
//!
//! ## 流式事件
//!
//! 所有 Provider 统一输出 `StreamEvent` 枚举，调用方无需关心底层 API 差异：
//! - `TextDelta` — 文本增量
//! - `ToolCallBegin/Delta/End` — 工具调用的开始/参数片段/结束
//! - `Done` — 响应结束（附带 token 用量）

pub mod anthropic_compatible;
pub mod llm_client;
pub mod provider_info;
pub mod responses_client;

use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};

// ─── 流式事件契约 ──────────────────────────────────────────────

/// 所有 Provider 统一输出的流式事件枚举
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    TextDelta { text: String },
    ToolCallBegin { id: String, name: String }, // LLM决定调用工具名
    ToolCallDelta { id: String, args_json: String }, // LLM逐步输出工具arg的JSON字符串
    ToolCallEnd { id: String }, // 工具参数调用完毕
    Thinking { text: String }, // 扩展思考 delta（对标 Claude Code extended thinking）
    Done { usage: TokenUsage }, // 整个响应结束，附带token用量统计
}

/// Token 用量统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

// ─── 消息模型 ──────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

/// 消息中的内容块（文本、工具调用、工具结果）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text { text: String },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value, // 任意json值，因为每个工具的参数结构不一样
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default)] //如果序列化后没有is_error,自动填 false
        is_error: bool,
    },
}

/// 一条消息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    pub fn assistant_tool_calls(calls: Vec<ContentBlock>) -> Self {
        Self {
            role: Role::Assistant,
            content: calls,
        }
    }

    pub fn tool_result(tool_use_id: String, content: String, is_error: bool) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            }],
        }
    }

    pub fn text_content(&self) -> Option<&str> {
        self.content.iter().find_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
    }
}

// ─── 工具定义（发给 LLM 的格式）──────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

// ─── Provider trait ────────────────────────────────────────────


#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("Network error: {0}")]
    Network(String),
    #[error("API error (status {status}): {message}")]
    Api { status: u16, message: String },
    #[error("Rate limited, retry after {retry_after_ms:?}ms")]
    RateLimited { retry_after_ms: Option<u64> },
    #[error("Serialization error: {0}")]
    Serialization(String),
    #[error("Stream parse error: {0}")]
    StreamParse(String),
}

pub type StreamResult = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;

impl crate::agent::retry::Retryable for ProviderError {
    fn is_retryable(&self) -> bool {
        match self {
            ProviderError::Network(_) => true,
            ProviderError::RateLimited { .. } => true,
            ProviderError::Api { status, .. } => *status >= 500,
            ProviderError::Serialization(_) => false,
            ProviderError::StreamParse(_) => false,
        }
    }
}

//  Provider 必须实现的接口
//  注意：Rust 1.75+ 已原生支持 trait 里的 async fn，但本项目使用了 dyn Provider（运行时动态选择），
//  而原生 async fn 返回 impl Future（大小编译期不确定），无法放入 dyn 的 vtable。
//  所以这里仍需 #[async_trait] 宏，它将返回值装箱为 Pin<Box<dyn Future>>（大小固定），从而兼容 dyn。
#[async_trait]
pub trait Provider: Send + Sync {
    /// 流式调用 LLM
    async fn stream(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<StreamResult, ProviderError>;

    /// 非流式调用（Context Manager 摘要用）
    async fn complete(
        &self,
        system: &str,
        messages: &[Message],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<String, ProviderError>;
}
