//! Provider — LLM 接入层
//!
//! 定义统一的 Provider trait 和跨 Provider 共享的消息模型。
//!
//! ## 三种实现（wire 协议收敛在此层，对上层完全屏蔽）
//!
//! - `llm_client` — OpenAI Chat Completions（`/chat/completions`）：glm/kimi/qwen/openrouter/ollama
//! - `responses_client` — OpenAI Responses（`/responses`）：deepseek（默认）/ OpenAI 官方
//! - `anthropic_compatible` — Anthropic Messages（`/v1/messages`）：Claude
//!
//! 三者统一用手动 reqwest + eventsource-stream SSE 解析（不依赖任何 LLM SDK），
//! 消息转换（`convert_messages`）和 SSE 事件解析各自独立实现。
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
use std::sync::Arc;

/// 从 AgentConfig 构建全部端点 provider（路由层入口）。
///
/// providers 为空时用内置默认端点（default_model 所属的内置 provider）。
/// 每个 provider 按其 `wire` 协议构建（Chat / Responses / AnthropicMessages），
/// headers 合并：ProviderInfo（静态 + env）打底，config.custom_headers 覆盖。
pub fn build_from_config(
    cfg: &crate::config::AgentConfig,
) -> Result<Vec<(Arc<dyn Provider>, provider_info::ProviderInfo)>, String> {
    use provider_info::{ProviderInfo, WireApi};

    let infos: Vec<ProviderInfo> = if cfg.providers.is_empty() {
        let catalog = provider_info::built_in_providers();
        let hit = catalog
            .values()
            .find(|p| p.models.contains(&cfg.default_model))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "默认模型 '{}' 不在任何内置 provider 的 models 中；\
                     请在 wem.json 的 [[agent.providers]] 配置该模型",
                    cfg.default_model
                )
            })?;
        vec![hit]
    } else {
        cfg.providers.clone()
    };

    let mut providers = Vec::new();
    for info in infos {
        let api_key = info.api_key().unwrap_or_default();
        let mut headers = info.headers_hashmap();
        for (k, v) in &cfg.custom_headers {
            headers.insert(k.clone(), v.clone());
        }
        let endpoint_model = info.models.first().cloned().unwrap_or_else(|| cfg.default_model.clone());
        let provider: Arc<dyn Provider> = match info.wire {
            WireApi::Chat => Arc::new(llm_client::LlmClient::new(
                api_key,
                info.base_url.clone(),
                endpoint_model,
                cfg.max_tokens,
                &headers,
                info.thinking_field,
            )),
            WireApi::Responses => Arc::new(responses_client::ResponsesClient::new(
                api_key,
                info.base_url.clone(),
                endpoint_model,
                cfg.max_tokens,
                &headers,
            )),
            WireApi::AnthropicMessages => Arc::new(anthropic_compatible::AnthropicProvider::new(
                api_key,
                info.base_url.clone(),
                endpoint_model,
                cfg.max_tokens,
                &headers,
            )),
        };
        providers.push((provider, info));
    }
    Ok(providers)
}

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
