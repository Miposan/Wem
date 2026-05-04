//! OpenAI Compatible Provider — 兼容 OpenAI Chat API 的流式实现
//!
//! 【整体思路】
//! 使用 `async-openai` crate 封装好的 Client，屏蔽了 HTTP/SSE 细节。
//! 适用于 OpenAI、DeepSeek、Moonshot 等兼容 OpenAI API 格式的服务商。
//!
//! 【与 Anthropic Provider 的区别】
//! - 这里用的是高层 SDK（async-openai），类型安全，代码更简洁
//! - Anthropic 那边用的是 SDK 类型 + 手动 HTTP（因为 SDK streaming 有生命周期限制）
//!
//! 【数据流】
//! ```
//! Provider::stream()
//!   │
//!   ├─ 1. 把内部 Message 转成 async-openai 的强类型消息
//!   ├─ 2. client.chat().create_stream(request)
//!   └─ 3. 映射 SDK 的 stream chunk → 我们的 StreamEvent
//! ```

use async_openai::config::OpenAIConfig;
use async_openai::types::chat::{
    ChatCompletionMessageToolCall, ChatCompletionMessageToolCalls,
    ChatCompletionRequestAssistantMessage, ChatCompletionRequestAssistantMessageContent,
    ChatCompletionRequestMessage, ChatCompletionRequestSystemMessage,
    ChatCompletionRequestSystemMessageContent, ChatCompletionRequestToolMessage,
    ChatCompletionRequestToolMessageContent, ChatCompletionRequestUserMessage,
    ChatCompletionRequestUserMessageContent, ChatCompletionTools, ChatCompletionTool,
    CreateChatCompletionRequest, FinishReason, FunctionCall,
};
use async_openai::types::chat::FunctionObject;
use async_trait::async_trait;
use futures::StreamExt;

use super::{Message, Provider, ProviderError, StreamEvent, StreamResult, TokenUsage, ToolDef};

/// OpenAI 兼容 Provider
///
/// 内部持有 async-openai 的 Client，配置好 API Key 和 Base URL 即可。
/// Base URL 可以指向任何兼容 OpenAI Chat API 的服务（DeepSeek、Moonshot 等）。
pub struct OpenAICompatibleProvider {
    client: async_openai::Client<OpenAIConfig>,  // async-openai 封装好的客户端
    model: String,     // 默认模型名
    max_tokens: u32,   // 最大输出 token
}

impl OpenAICompatibleProvider {
    /// 简易构造：只需要 API Key + Base URL + 模型名
    pub fn new(api_key: String, base_url: String, model: String) -> Self {
        Self::with_headers(api_key, base_url, model, std::collections::HashMap::new())
    }

    /// 完整构造：支持自定义 HTTP Headers（某些服务商需要额外的鉴权 header）
    pub fn with_headers(
        api_key: String,
        base_url: String,
        model: String,
        custom_headers: std::collections::HashMap<String, String>,
    ) -> Self {
        let mut config = OpenAIConfig::new();
        if !api_key.is_empty() {
            config = config.with_api_key(&api_key);
        }
        config = config.with_api_base(&base_url);

        let http_client = if custom_headers.is_empty() {
            reqwest::Client::new()
        } else {
            let mut headers = reqwest::header::HeaderMap::new();
            for (k, v) in &custom_headers {
                if let (Ok(name), Ok(value)) = (
                    reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                    reqwest::header::HeaderValue::from_str(v),
                ) {
                    headers.insert(name, value);
                }
            }
            reqwest::Client::builder()
                .default_headers(headers)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        };

        Self {
            client: async_openai::Client::with_config(config).with_http_client(http_client),
            model,
            max_tokens: 16384,
        }
    }

    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = max_tokens;
        self
    }

    /// 将内部 Message 列表转换为 async-openai 的强类型消息格式
    ///
    /// OpenAI 和 Anthropic 消息格式的一个重要区别：
    /// - OpenAI: System 消息作为 messages 数组的一条，role = "system"
    /// - Anthropic: System prompt 放在请求体的顶层 system 字段
    ///
    /// 转换规则：
    /// - System → ChatCompletionRequestSystemMessage
    /// - User+Text → ChatCompletionRequestUserMessage
    /// - User+ToolResult → ChatCompletionRequestToolMessage
    /// - Assistant+ToolUse → ChatCompletionRequestAssistantMessage (带 tool_calls)
    fn convert_messages(messages: &[Message]) -> Vec<ChatCompletionRequestMessage> {
        let mut result = Vec::new();
        for msg in messages {
            match msg.role {
                super::Role::System => {
                    let text = msg.text_content().unwrap_or("").to_string();
                    result.push(ChatCompletionRequestMessage::System(
                        ChatCompletionRequestSystemMessage {
                            content: ChatCompletionRequestSystemMessageContent::Text(text),
                            ..Default::default()
                        },
                    ));
                }
                super::Role::User => {
                    for block in &msg.content {
                        match block {
                            super::ContentBlock::Text { text } => {
                                result.push(ChatCompletionRequestMessage::User(
                                    ChatCompletionRequestUserMessage {
                                        content: ChatCompletionRequestUserMessageContent::Text(
                                            text.clone(),
                                        ),
                                        ..Default::default()
                                    },
                                ));
                            }
                            super::ContentBlock::ToolResult {
                                tool_use_id, content, ..
                            } => {
                                result.push(ChatCompletionRequestMessage::Tool(
                                    ChatCompletionRequestToolMessage {
                                        content: ChatCompletionRequestToolMessageContent::Text(
                                            content.clone(),
                                        ),
                                        tool_call_id: tool_use_id.clone(),
                                    },
                                ));
                            }
                            _ => {}
                        }
                    }
                }
                super::Role::Assistant => {
                    let has_tool_use = msg
                        .content
                        .iter()
                        .any(|b| matches!(b, super::ContentBlock::ToolUse { .. }));
                    if has_tool_use {
                        let mut text_parts = Vec::new();
                        let mut tool_calls = Vec::new();
                        for block in &msg.content {
                            match block {
                                super::ContentBlock::Text { text } => text_parts.push(text.clone()),
                                super::ContentBlock::ToolUse { id, name, input } => {
                                    tool_calls.push(ChatCompletionMessageToolCalls::Function(
                                        ChatCompletionMessageToolCall {
                                            id: id.clone(),
                                            function: FunctionCall {
                                                name: name.clone(),
                                                arguments: input.to_string(),
                                            },
                                        },
                                    ));
                                }
                                _ => {}
                            }
                        }
                        result.push(ChatCompletionRequestMessage::Assistant(
                            ChatCompletionRequestAssistantMessage {
                                content: if text_parts.is_empty() {
                                    None
                                } else {
                                    Some(ChatCompletionRequestAssistantMessageContent::Text(
                                        text_parts.join(""),
                                    ))
                                },
                                tool_calls: if tool_calls.is_empty() {
                                    None
                                } else {
                                    Some(tool_calls)
                                },
                                ..Default::default()
                            },
                        ));
                    } else if let Some(text) = msg.text_content() {
                        result.push(ChatCompletionRequestMessage::Assistant(
                            ChatCompletionRequestAssistantMessage {
                                content: Some(ChatCompletionRequestAssistantMessageContent::Text(
                                    text.to_string(),
                                )),
                                ..Default::default()
                            },
                        ));
                    }
                }
            }
        }
        result
    }

    /// 将内部 ToolDef 转换为 OpenAI Function Calling 格式
    fn convert_tools(tools: &[ToolDef]) -> Vec<ChatCompletionTools> {
        tools
            .iter()
            .map(|t| {
                ChatCompletionTools::Function(ChatCompletionTool {
                    function: FunctionObject {
                        name: t.name.clone(),
                        description: Some(t.description.clone()),
                        parameters: Some(t.input_schema.clone()),
                        ..Default::default()
                    },
                })
            })
            .collect()
    }
}

#[async_trait]
impl Provider for OpenAICompatibleProvider {
    /// 流式调用 LLM — 核心方法
    ///
    /// 发送对话历史和工具定义，返回一个异步 stream，
    /// 调用方可以逐个消费 StreamEvent 来实现"打字机效果"和工具调用。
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

        // OpenAI 的 system prompt 是 messages 数组的第一条
        let mut chat_messages = Self::convert_messages(messages);
        chat_messages.insert(
            0,
            ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
                content: ChatCompletionRequestSystemMessageContent::Text(system.to_string()),
                ..Default::default()
            }),
        );

        let request = CreateChatCompletionRequest {
            model: selected_model.to_string(),
            messages: chat_messages,
            temperature: if temperature > 0.0 { Some(temperature) } else { None },
            max_completion_tokens: Some(self.max_tokens),
            stream: Some(true),  // 启用流式
            tools: if tools.is_empty() {
                None
            } else {
                Some(Self::convert_tools(tools))
            },
            ..Default::default()
        };

        // async-openai 一行搞定流式请求，不需要手动解析 SSE
        let stream = self
            .client
            .chat()
            .create_stream(request)  // 返回 Stream<ChatCompletionChunk>
            .await
            .map_err(|e| match e {
                async_openai::error::OpenAIError::ApiError(api_err) => ProviderError::Api {
                    // async-openai 不暴露 HTTP status code，用 code 字段代替
                    status: api_err.code
                        .as_deref()
                        .and_then(|s| s.parse::<u16>().ok())
                        .unwrap_or(0),
                    message: api_err.message,
                },
                other => ProviderError::Network(other.to_string()),
            })?;

        // 将 SDK 的 stream chunk 映射为我们的 StreamEvent
        let mapped = stream.flat_map(|result| {
            let events: Vec<Result<StreamEvent, ProviderError>> = match result {
                Ok(response) => {
                    let mut events = Vec::new();
                    for choice in &response.choices {
                        let delta = &choice.delta;

                        // ── 文本增量 ──
                        if let Some(ref content) = delta.content {
                            if !content.is_empty() {
                                events.push(StreamEvent::TextDelta {
                                    text: content.clone(),
                                });
                            }
                        }

                        // ── 工具调用增量 ──
                        // OpenAI 的 tool_calls 是一个数组，每个元素可能有 id/function 同时出现
                        if let Some(ref tool_calls) = delta.tool_calls {
                            for tc in tool_calls {
                                // 有 id + function.name → 工具调用开始
                                if let Some(ref id) = tc.id {
                                    if let Some(ref func) = tc.function {
                                        if let Some(ref name) = func.name {
                                            events.push(StreamEvent::ToolCallBegin {
                                                id: id.clone(),
                                                name: name.clone(),
                                            });
                                        }
                                    }
                                }
                                // 有 function.arguments → 参数 JSON 片段
                                if let Some(ref func) = tc.function {
                                    if let Some(ref args) = func.arguments {
                                        if !args.is_empty() {
                                            events.push(StreamEvent::ToolCallDelta {
                                                id: String::new(),
                                                args_json: args.clone(),
                                            });
                                        }
                                    }
                                }
                            }
                        }

                        // ── 工具调用结束 ──
                        if choice.finish_reason == Some(FinishReason::ToolCalls) {
                            events.push(StreamEvent::ToolCallEnd { id: String::new() });
                        }
                    }
                    if events.is_empty() {
                        if response
                            .choices
                            .first()
                            .and_then(|c| c.finish_reason)
                            == Some(FinishReason::Stop)
                        {
                            vec![Ok(StreamEvent::Done {
                                usage: TokenUsage {
                                    input_tokens: 0,
                                    output_tokens: 0,
                                },
                            })]
                        } else {
                            vec![]
                        }
                    } else {
                        events.into_iter().map(Ok).collect()
                    }
                }
                Err(e) => vec![Err(ProviderError::StreamParse(e.to_string()))],
            };
            futures::stream::iter(events)
        });

        Ok(Box::pin(mapped))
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

        let mut chat_messages = Self::convert_messages(messages);
        chat_messages.insert(
            0,
            ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
                content: ChatCompletionRequestSystemMessageContent::Text(system.to_string()),
                ..Default::default()
            }),
        );

        let request = CreateChatCompletionRequest {
            model: selected_model.to_string(),
            messages: chat_messages,
            temperature: if temperature > 0.0 { Some(temperature) } else { None },
            max_completion_tokens: Some(self.max_tokens),
            stream: Some(false),
            ..Default::default()
        };

        let response = self
            .client
            .chat()
            .create(request)
            .await
            .map_err(|e| match e {
                async_openai::error::OpenAIError::ApiError(api_err) => ProviderError::Api {
                    status: api_err.code
                        .as_deref()
                        .and_then(|s| s.parse::<u16>().ok())
                        .unwrap_or(0),
                    message: api_err.message,
                },
                other => ProviderError::Network(other.to_string()),
            })?;

        Ok(response
            .choices
            .first()
            .and_then(|c| c.message.content.clone())
            .unwrap_or_default())
    }
}
