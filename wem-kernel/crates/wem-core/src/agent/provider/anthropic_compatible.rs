//! Anthropic Compatible Provider — Claude / 兼容 API 的流式实现
//!
//! 【整体思路】
//! 这个文件实现了 `Provider` trait，专门对接 Anthropic Claude API。
//!
//! 【为什么不直接用 SDK 的 streaming？】
//! anthropic-ai-sdk 的 `create_message_streaming()` 返回的 stream 借用了 `&self`
//! 和 `&body`，导致生命周期无法满足 `Provider::stream()` 返回 `'static` stream 的要求。
//! 所以折中方案：用 SDK 的**类型定义**（反序列化 SSE 事件），
//! 但 HTTP 层用 reqwest + eventsource-stream 自己管理。
//!
//! 【数据流】
//! ```text
//! Provider::stream()
//!   │
//!   ├─ 1. 把内部 Message 转成 Anthropic JSON 格式
//!   ├─ 2. reqwest POST → Anthropic API
//!   ├─ 3. byte stream → SSE 事件流 (eventsource_stream)
//!   ├─ 4. SSE JSON → SDK StreamEvent (serde 反序列化)
//!   └─ 5. SDK StreamEvent → 我们的 StreamEvent (统一输出)
//! ```

use async_trait::async_trait;
use eventsource_stream::Eventsource; // 把 reqwest byte stream 解析为 SSE 事件
use futures::StreamExt;              // 提供 .map() 等流操作
use reqwest::Client;                 // HTTP 客户端，手动发请求
use serde::Serialize;

// 只用 SDK 的类型定义（反序列化用），不用它的 Client
use anthropic_ai_sdk::types::message::{
    ContentBlockDelta, StreamEvent as SdkStreamEvent,
};

use super::{Message, Provider, ProviderError, StreamEvent, StreamResult, TokenUsage, ToolDef};

// ─── Anthropic API 请求结构 ───────────────────────────────────────
// 对应 POST /v1/messages 的请求体
// 文档: https://docs.anthropic.com/en/api/messages

#[derive(Debug, Serialize)]
struct MessagesRequest {
    model: String,            // 模型名，如 "claude-sonnet-4-20250514"
    max_tokens: u32,          // 最大输出 token 数
    system: String,           // System Prompt（Anthropic 放在顶层字段，不在 messages 里）
    messages: Vec<serde_json::Value>, // 对话历史
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<serde_json::Value>,   // 可调用的工具列表
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,        // 0.0 ~ 1.0，None 则用 API 默认值
    stream: bool,                    // true = SSE 流式返回，false = 一次性返回
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<serde_json::Value>, // 扩展思考（{"type":"enabled","budget_tokens":N}）
}

// ─── AnthropicProvider ─────────────────────────────────────────
// 持有 HTTP 客户端和 API 配置，实现 Provider trait

pub struct AnthropicProvider {
    client: Client,       // reqwest HTTP 客户端（可复用连接池）
    api_key: String,      // Anthropic API Key
    base_url: String,     // API 基地址，默认 https://api.anthropic.com/v1
    model: String,        // 默认模型
    max_tokens: u32,      // 默认最大输出 token
}

impl AnthropicProvider {
    pub fn new(api_key: String) -> Self {
        Self {
            client: Client::new(),
            api_key,
            base_url: "https://api.anthropic.com/v1".to_string(),
            model: "claude-sonnet-4-20250514".to_string(),
            max_tokens: 16384,
        }
    }

    pub fn with_base_url(mut self, url: String) -> Self {
        self.base_url = url;
        self
    }

    pub fn with_model(mut self, model: String) -> Self {
        self.model = model;
        self
    }

    /// 将内部 Message 列表转换为 Anthropic API 要求的 JSON 格式
    ///
    /// 关键差异：
    /// - Anthropic 的 system prompt 不在 messages 里（放在请求体的顶层 system 字段）
    /// - Anthropic 只认 "user" / "assistant" 两种 role
    /// - content 可以是纯字符串，也可以是 content block 数组
    fn convert_messages(messages: &[Message]) -> Vec<serde_json::Value> {
        messages
            .iter()
            // 过滤掉 System 角色消息（system prompt 已在请求体顶层）
            .filter(|m| m.role != super::Role::System)
            .map(|m| {
                let role = match m.role {
                    super::Role::User | super::Role::System => "user",
                    super::Role::Assistant => "assistant",
                };
                let content = match m.content.len() {
                    0 => serde_json::Value::String(String::new()),
                    1 => match &m.content[0] {
                        super::ContentBlock::Text { text } => serde_json::Value::String(text.clone()),
                        super::ContentBlock::ToolUse { id, name, input } => serde_json::json!([{
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": input,
                        }]),
                        super::ContentBlock::ToolResult { tool_use_id, content, is_error } => serde_json::json!([{
                            "type": "tool_result",
                            "tool_use_id": tool_use_id,
                            "content": content,
                            "is_error": is_error,
                        }]),
                    },
                    _ => {
                        let blocks: Vec<serde_json::Value> = m.content.iter().map(|b| match b {
                            super::ContentBlock::Text { text } => serde_json::json!({
                                "type": "text",
                                "text": text,
                            }),
                            super::ContentBlock::ToolUse { id, name, input } => serde_json::json!({
                                "type": "tool_use",
                                "id": id,
                                "name": name,
                                "input": input,
                            }),
                            super::ContentBlock::ToolResult { tool_use_id, content, is_error } => serde_json::json!({
                                "type": "tool_result",
                                "tool_use_id": tool_use_id,
                                "content": content,
                                "is_error": is_error,
                            }),
                        }).collect();
                        serde_json::Value::Array(blocks)
                    }
                };
                serde_json::json!({ "role": role, "content": content })
            })
            .collect()
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    async fn stream(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<StreamResult, ProviderError> {
        // 如果调用方指定了 model 且非空，用它；否则用实例默认模型
        let selected_model = model
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(&self.model);

        // 把内部 ToolDef 转为 Anthropic 工具 JSON 格式
        let sdk_tools: Vec<serde_json::Value> = tools
            .iter()
            .map(|t| serde_json::json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.input_schema,
            }))
            .collect();

        let body = MessagesRequest {
            model: selected_model.to_string(),
            max_tokens: self.max_tokens,
            system: system.to_string(),
            messages: Self::convert_messages(messages),
            tools: sdk_tools,
            temperature: if temperature != 0.0 { Some(temperature) } else { None },
            stream: true, // 流式模式
            thinking: Some(serde_json::json!({ "type": "enabled", "budget_tokens": 4096 })),
        };

        // ── 发送 HTTP 请求 ──
        let resp = self
            .client
            .post(format!("{}/messages", self.base_url))
            .header("x-api-key", &self.api_key)          // Anthropic 用这个 header 传 API Key
            .header("anthropic-version", "2023-06-01")    // 必须，指定 API 版本
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| ProviderError::Network(e.to_string()))?;

        // ── 处理非 2xx 错误 ──
        let status = resp.status();
        if !status.is_success() {
            let status_code = status.as_u16();
            let body_text = resp.text().await.unwrap_or_default();
            // 429 限流：特殊处理，携带建议重试间隔
            if status_code == 429 {
                let retry_ms = body_text.contains("rate_limit").then(|| 5000u64);
                return Err(ProviderError::RateLimited { retry_after_ms: retry_ms });
            }
            return Err(ProviderError::Api {
                status: status_code,
                message: body_text,
            });
        }

        // ── 流式处理管道 ──
        // byte stream → SSE 事件流 → SDK StreamEvent → 我们的 StreamEvent
        let stream = resp
            .bytes_stream()
            .eventsource()
            .map(move |result| {
                match result {
                    Ok(event) => {
                        if event.data == "[DONE]" {
                            return Ok(StreamEvent::Done {
                                usage: TokenUsage {
                                    input_tokens: 0,
                                    output_tokens: 0,
                                },
                            });
                        }
                        match serde_json::from_str::<SdkStreamEvent>(&event.data) {
                            Ok(evt) => match evt {
                                SdkStreamEvent::ContentBlockStart { content_block, .. } => match content_block {
                                    anthropic_ai_sdk::types::message::ContentBlock::Text { .. } => {
                                        Ok(StreamEvent::TextDelta { text: String::new() })
                                    }
                                    anthropic_ai_sdk::types::message::ContentBlock::ToolUse { id, name, .. } => {
                                        Ok(StreamEvent::ToolCallBegin { id, name })
                                    }
                                    _ => Ok(StreamEvent::TextDelta { text: String::new() }),
                                },
                                SdkStreamEvent::ContentBlockDelta { delta, .. } => match delta {
                                    ContentBlockDelta::TextDelta { text } => {
                                        Ok(StreamEvent::TextDelta { text })
                                    }
                                    ContentBlockDelta::InputJsonDelta { partial_json } => {
                                        Ok(StreamEvent::ToolCallDelta {
                                            id: String::new(),
                                            args_json: partial_json,
                                        })
                                    }
                                    ContentBlockDelta::ThinkingDelta { thinking } => {
                                        Ok(StreamEvent::Thinking { text: thinking })
                                    }
                                    _ => Ok(StreamEvent::TextDelta { text: String::new() }),
                                },
                                SdkStreamEvent::ContentBlockStop { .. } => {
                                    Ok(StreamEvent::ToolCallEnd { id: String::new() })
                                }
                                SdkStreamEvent::MessageDelta { usage, .. } => Ok(StreamEvent::Done {
                                    usage: TokenUsage {
                                        input_tokens: 0,
                                        output_tokens: usage.map(|u| u.output_tokens).unwrap_or(0),
                                    },
                                }),
                                SdkStreamEvent::MessageStart { .. } | SdkStreamEvent::Ping => {
                                    Ok(StreamEvent::TextDelta { text: String::new() })
                                }
                                SdkStreamEvent::MessageStop => Ok(StreamEvent::Done {
                                    usage: TokenUsage {
                                        input_tokens: 0,
                                        output_tokens: 0,
                                    },
                                }),
                                SdkStreamEvent::Error { error } => Err(ProviderError::Api {
                                    status: 500,
                                    message: format!("{}: {}", error.type_, error.message),
                                }),
                            },
                            Err(e) => Err(ProviderError::StreamParse(format!(
                                "Failed to parse SSE data: {} — data: {}",
                                e,
                                &event.data[..event.data.len().min(200)]
                            ))),
                        }
                    }
                    Err(e) => Err(ProviderError::StreamParse(e.to_string())),
                }
            });

        Ok(Box::pin(stream))
    }

    /// 非流式调用 — 一次性返回完整文本
    /// 主要供 ContextManager 做上下文压缩/摘要时使用
    async fn complete(
        &self,
        system: &str,
        messages: &[Message],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<String, ProviderError> {
        let selected_model = model
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(&self.model);

        let body = MessagesRequest {
            model: selected_model.to_string(),
            max_tokens: self.max_tokens,
            system: system.to_string(),
            messages: Self::convert_messages(messages),
            tools: vec![],
            temperature: if temperature != 0.0 { Some(temperature) } else { None },
            stream: false,
            thinking: None, // 非流式（摘要用）不开 thinking
        };

        let resp = self
            .client
            .post(format!("{}/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| ProviderError::Network(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let status_code = status.as_u16();
            let body_text = resp.text().await.unwrap_or_default();
            return Err(ProviderError::Api {
                status: status_code,
                message: body_text,
            });
        }

        let json: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Serialization(e.to_string()))?;

        Ok(json["content"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find_map(|block| {
                    if block["type"] == "text" {
                        block["text"].as_str()
                    } else {
                        None
                    }
                })
            })
            .unwrap_or("")
            .to_string())
    }
}
