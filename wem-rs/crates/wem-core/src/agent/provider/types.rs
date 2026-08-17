//! Provider 类型定义（流式事件 + 错误 + trait）
//!
//! 与具体 API（Chat/Responses/Anthropic）无关的共享类型。
//! 消息模型（Role/ContentBlock/Message）是客户端↔服务端协议，在 wem-protocol。

use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;

// 消息模型（协议类型，re-export）
pub use wem_protocol::message::{ContentBlock, Message, Role};

// ─── 工具定义 ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

// ─── 流式事件 ──────────────────────────────────────────────

/// 所有 Provider 统一输出的流式事件枚举（服务端↔LLM）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    TextDelta { text: String },
    ToolCallBegin { id: String, name: String },
    ToolCallDelta { id: String, args_json: String },
    ToolCallEnd { id: String },
    Thinking { text: String },
    Done { usage: TokenUsage },
}

/// Token 用量统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

// ─── Provider trait + 错误 ─────────────────────────────────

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

/// Provider 必须实现的接口
#[async_trait]
pub trait Provider: Send + Sync {
    async fn stream(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<StreamResult, ProviderError>;

    async fn complete(
        &self,
        system: &str,
        messages: &[Message],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<String, ProviderError>;
}

// ─── 模型名规范化 ──────────────────────────────────────────

/// 规范化模型名：剥离 Claude Code 风格上下文标注后缀（`[1M]`/`[200k]` 等）。
///
/// 这些标注是模型 ID 的展示约定（`deepseek-v4-flash[1M]` 标示长上下文变体），
/// 仅用于 UI/配置层；API 只认纯名（deepseek Responses 端点带标注直接 400）。
/// 三协议统一在请求前剥离。
pub fn normalize_model(name: &str) -> String {
    match name.find('[') {
        Some(idx) if name.ends_with(']') => name[..idx].to_string(),
        _ => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_model_strips_context_suffix() {
        assert_eq!(normalize_model("deepseek-v4-flash[1M]"), "deepseek-v4-flash");
        assert_eq!(normalize_model("claude-sonnet-4-5[200k]"), "claude-sonnet-4-5");
        // 无标注的原样返回
        assert_eq!(normalize_model("deepseek-v4-flash"), "deepseek-v4-flash");
    }
}
