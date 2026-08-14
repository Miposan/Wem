//! LlmClient — 统一的 OpenAI Chat Completions 兼容协议客户端（手动 reqwest + SSE）
//!
//! 手动 SSE 解析（而非 SDK 强类型 delta），从而能拿到 `reasoning_content`
//! （GLM/DeepSeek/Kimi 的思考链）、cache 命中等任意字段——delta 是 `serde_json::Value`，
//! 任意字段都能解析。
//!
//! 【数据流】
//! ```text
//! Provider::stream()
//!   ├─ convert_messages: Message → OpenAI JSON
//!   ├─ reqwest POST {base_url}/chat/completions (stream:true)
//!   ├─ bytes_stream → eventsource → SSE event
//!   └─ parse_chunk: delta.{reasoning_content,content,tool_calls} → StreamEvent
//! ```

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};

use super::provider_info::ThinkingField;
use super::{Message, Provider, ProviderError, Role, StreamEvent, StreamResult, TokenUsage, ToolDef};

/// 统一的 OpenAI 兼容协议客户端
pub struct LlmClient {
    http: Client,
    api_key: String,
    base_url: String,
    model: String,
    max_tokens: u32,
    /// custom_headers 是否已含 Authorization —— 有则不再自动加 Bearer（Azure 等自定义鉴权）
    has_custom_auth: bool,
    /// 思考链字段名（驱动 parse_chunk 解析 reasoning_content/thinking/reasoning）
    thinking_field: Option<ThinkingField>,
}

impl LlmClient {
    /// 构造：api_key + base_url + model + 自定义 headers + thinking_field
    pub fn new(
        api_key: String,
        base_url: String,
        model: String,
        max_tokens: u32,
        custom_headers: &std::collections::HashMap<String, String>,
        thinking_field: Option<ThinkingField>,
    ) -> Self {
        // custom_headers 若含 Authorization，视为用户接管鉴权（Azure api-key 等），不再自动加 Bearer
        let has_custom_auth = custom_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"));
        let http = if custom_headers.is_empty() {
            Client::new()
        } else {
            let mut headers = reqwest::header::HeaderMap::new();
            for (k, v) in custom_headers {
                if let (Ok(name), Ok(value)) = (
                    reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                    reqwest::header::HeaderValue::from_str(v),
                ) {
                    headers.insert(name, value);
                }
            }
            Client::builder()
                .default_headers(headers)
                .build()
                .unwrap_or_else(|_| Client::new())
        };
        Self { http, api_key, base_url, model, max_tokens, has_custom_auth, thinking_field }
    }

    /// 给请求加 Authorization Bearer，除非：
    /// - api_key 为空（ollama/vLLM 等本地 provider 不需要 key，发空 Bearer 会被严格网关 401）
    /// - custom_headers 已含 Authorization（用户接管鉴权，避免同名 header 冲突）
    fn auth_req(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if !self.has_custom_auth && !self.api_key.is_empty() {
            req.header("Authorization", format!("Bearer {}", self.api_key))
        } else {
            req
        }
    }

    /// 内部 Message → OpenAI Chat messages JSON
    ///
    /// OpenAI 约定：system 作为 messages 第一条；tool 结果用 role="tool"；
    /// assistant 工具调用用 tool_calls 数组。
    fn convert_messages(system: &str, messages: &[Message]) -> Vec<Value> {
        let mut out = vec![json!({ "role": "system", "content": system })];
        for msg in messages {
            match msg.role {
                Role::System => {
                    // 已有顶层 system，额外的 system 消息也并入
                    if let Some(t) = msg.text_content() {
                        out.push(json!({ "role": "system", "content": t }));
                    }
                }
                Role::User => {
                    for block in &msg.content {
                        match block {
                            super::ContentBlock::Text { text } => {
                                out.push(json!({ "role": "user", "content": text }));
                            }
                            super::ContentBlock::ToolResult { tool_use_id, content, .. } => {
                                out.push(json!({
                                    "role": "tool",
                                    "tool_call_id": tool_use_id,
                                    "content": content,
                                }));
                            }
                            _ => {}
                        }
                    }
                }
                Role::Assistant => {
                    let has_tool = msg.content.iter().any(|b| matches!(b, super::ContentBlock::ToolUse { .. }));
                    if has_tool {
                        let mut text_parts: Vec<&str> = Vec::new();
                        let mut tool_calls: Vec<Value> = Vec::new();
                        for block in &msg.content {
                            match block {
                                super::ContentBlock::Text { text } => text_parts.push(text.as_str()),
                                super::ContentBlock::ToolUse { id, name, input } => {
                                    tool_calls.push(json!({
                                        "id": id,
                                        "type": "function",
                                        "function": { "name": name, "arguments": input.to_string() }
                                    }));
                                }
                                _ => {}
                            }
                        }
                        out.push(json!({
                            "role": "assistant",
                            "content": if text_parts.is_empty() { Value::Null } else { Value::String(text_parts.join("")) },
                            "tool_calls": tool_calls,
                        }));
                    } else if let Some(t) = msg.text_content() {
                        out.push(json!({ "role": "assistant", "content": t }));
                    }
                }
            }
        }
        out
    }

    /// ToolDef → OpenAI function tools JSON
    fn convert_tools(tools: &[ToolDef]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }
            }))
            .collect()
    }

    /// endpoint：{base_url}/chat/completions
    fn endpoint(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        format!("{}/chat/completions", base)
    }

    /// 流式调用核心：POST + 手动 SSE 解析
    async fn stream_chat(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<StreamResult, ProviderError> {
        let selected_model = model.filter(|m| !m.trim().is_empty()).unwrap_or(self.model.as_str());

        // 同时发 max_tokens（glm/deepseek/kimi 等）与 max_completion_tokens（OpenAI o1/o3 系列只认后者）；
        // 严格忽略未知字段的 provider 会各取所需，互不冲突
        let mut body = json!({
            "model": selected_model,
            "messages": Self::convert_messages(system, messages),
            "temperature": if temperature > 0.0 { Some(temperature) } else { None },
            "max_tokens": self.max_tokens,
            "max_completion_tokens": self.max_tokens,
            "stream": true,
            // 末尾返回 usage（状态栏 token 统计必需）；glm/deepseek/OpenAI 均支持。
            // 极少数不支持 stream_options 的 provider（部分旧版 vLLM）需后续 capability 驱动降级。
            "stream_options": { "include_usage": true },
            // 强制串行工具调用：parse_chunk 是单槽 current_tool_call 消费模型（ToolCallBegin
            // 覆盖前一个），并行多调用会导致除最后一个外的工具调用参数丢失（静默数据丢失）。
            // 与 Responses 协议的 parallel_tool_calls:false 一致。
            "parallel_tool_calls": false,
        });
        // tools 仅在非空时插入字段（空时发 `"tools": null` 会被严格 provider 拒绝）
        if !tools.is_empty() {
            body["tools"] = Value::Array(Self::convert_tools(tools));
        }

        let resp = self
            .auth_req(
                self.http
                    .post(self.endpoint())
                    .header("content-type", "application/json")
                    .json(&body),
            )
            .send()
            .await
            .map_err(|e| ProviderError::Network(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let code = status.as_u16();
            let body_text = resp.text().await.unwrap_or_default();
            if code == 429 {
                return Err(ProviderError::RateLimited { retry_after_ms: Some(5000) });
            }
            return Err(ProviderError::Api { status: code, message: body_text });
        }

        // byte stream → SSE → 解析每个 chunk → StreamEvent（一个 chunk 可产出多个事件）
        let thinking_field = self.thinking_field;
        let stream = resp
            .bytes_stream()
            .eventsource()
            .flat_map(move |result| {
                let events: Vec<Result<StreamEvent, ProviderError>> = match result {
                    Ok(event) => parse_chunk(&event.data, thinking_field),
                    Err(e) => vec![Err(ProviderError::StreamParse(e.to_string()))],
                };
                futures::stream::iter(events)
            });

        Ok(Box::pin(stream))
    }

    /// 非流式调用（ContextManager 摘要用）
    async fn complete_chat(
        &self,
        system: &str,
        messages: &[Message],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<String, ProviderError> {
        let selected_model = model.filter(|m| !m.trim().is_empty()).unwrap_or(self.model.as_str());
        let body = json!({
            "model": selected_model,
            "messages": Self::convert_messages(system, messages),
            "temperature": if temperature > 0.0 { Some(temperature) } else { None },
            "max_tokens": self.max_tokens,
            "max_completion_tokens": self.max_tokens,
            "stream": false,
        });

        let resp = self
            .auth_req(
                self.http
                    .post(self.endpoint())
                    .header("content-type", "application/json")
                    .json(&body),
            )
            .send()
            .await
            .map_err(|e| ProviderError::Network(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let code = status.as_u16();
            let body_text = resp.text().await.unwrap_or_default();
            return Err(ProviderError::Api { status: code, message: body_text });
        }

        let json: Value = resp.json().await.map_err(|e| ProviderError::Serialization(e.to_string()))?;
        Ok(json["choices"]
            .get(0)
            .and_then(|c| c["message"]["content"].as_str())
            .unwrap_or("")
            .to_string())
    }
}

#[async_trait]
impl Provider for LlmClient {
    async fn stream(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<StreamResult, ProviderError> {
        self.stream_chat(system, messages, tools, temperature, model).await
    }

    async fn complete(
        &self,
        system: &str,
        messages: &[Message],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<String, ProviderError> {
        self.complete_chat(system, messages, temperature, model).await
    }
}

/// 解析一个 SSE data payload（OpenAI Chat chunk JSON 或 "[DONE]"）→ StreamEvent 列表
///
/// 关键字段：
/// - `choices[].delta.<thinking_field>` → Thinking（按 provider 配置的字段名解析）
/// - `choices[].delta.content` → TextDelta
/// - `choices[].delta.tool_calls[]` → ToolCallBegin/Delta
/// - `choices[].finish_reason == "tool_calls"` → ToolCallEnd
/// - `usage`（include_usage 的末尾 chunk）→ Done
fn parse_chunk(data: &str, thinking_field: Option<ThinkingField>) -> Vec<Result<StreamEvent, ProviderError>> {
    let mut events: Vec<Result<StreamEvent, ProviderError>> = Vec::new();

    // [DONE] 标记：usage 应已在前一个 chunk 发出；若无则补空 Done
    if data.trim() == "[DONE]" {
        events.push(Ok(StreamEvent::Done {
            usage: TokenUsage { input_tokens: 0, output_tokens: 0 },
        }));
        return events;
    }

    let json: Value = match serde_json::from_str(data) {
        Ok(v) => v,
        Err(e) => {
            events.push(Err(ProviderError::StreamParse(format!(
                "chunk parse failed: {e}"
            ))));
            return events;
        }
    };

    // thinking 字段名（按 provider 配置，None 则不解析思考链）
    let thinking_key: Option<&str> = match thinking_field {
        Some(ThinkingField::ReasoningContent) => Some("reasoning_content"),
        Some(ThinkingField::Thinking) => Some("thinking"),
        Some(ThinkingField::Reasoning) => Some("reasoning"),
        None => None,
    };

    // choices
    if let Some(choices) = json["choices"].as_array() {
        for choice in choices {
            let delta = &choice["delta"];

            // 思考链 → Thinking（按 thinking_field 配置的字段名）
            if let Some(key) = thinking_key {
                if let Some(t) = delta[key].as_str() {
                    if !t.is_empty() {
                        events.push(Ok(StreamEvent::Thinking { text: t.to_string() }));
                    }
                }
            }

            // 正文 → TextDelta
            if let Some(c) = delta["content"].as_str() {
                if !c.is_empty() {
                    events.push(Ok(StreamEvent::TextDelta { text: c.to_string() }));
                }
            }

            // 工具调用增量
            if let Some(tcs) = delta["tool_calls"].as_array() {
                for tc in tcs {
                    // id + function.name 同时出现 → 工具调用开始
                    if let Some(id) = tc["id"].as_str() {
                        if let Some(name) = tc["function"]["name"].as_str() {
                            events.push(Ok(StreamEvent::ToolCallBegin {
                                id: id.to_string(),
                                name: name.to_string(),
                            }));
                        }
                    }
                    // function.arguments 片段 → ToolCallDelta
                    if let Some(args) = tc["function"]["arguments"].as_str() {
                        if !args.is_empty() {
                            events.push(Ok(StreamEvent::ToolCallDelta {
                                id: String::new(),
                                args_json: args.to_string(),
                            }));
                        }
                    }
                }
            }

            // finish_reason
            if let Some(fr) = choice["finish_reason"].as_str() {
                if fr == "tool_calls" {
                    events.push(Ok(StreamEvent::ToolCallEnd { id: String::new() }));
                }
            }
        }
    }

    // usage（include_usage 的末尾 chunk，choices 可能为空）
    if let Some(u) = json.get("usage") {
        if !u.is_null() {
            events.push(Ok(StreamEvent::Done {
                usage: TokenUsage {
                    input_tokens: u["prompt_tokens"].as_u64().unwrap_or(0) as u32,
                    output_tokens: u["completion_tokens"].as_u64().unwrap_or(0) as u32,
                },
            }));
        }
    }

    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_text_delta() {
        let data = r#"{"choices":[{"delta":{"content":"hello"}}]}"#;
        let events = parse_chunk(data, None);
        assert!(matches!(events[0], Ok(StreamEvent::TextDelta { .. })));
    }

    #[test]
    fn parse_reasoning_content() {
        // GLM/DeepSeek 思考链：thinking_field = ReasoningContent 解析 reasoning_content
        let data = r#"{"choices":[{"delta":{"reasoning_content":"思考中..."}}]}"#;
        let events = parse_chunk(data, Some(ThinkingField::ReasoningContent));
        assert!(matches!(events[0], Ok(StreamEvent::Thinking { .. })));
    }

    #[test]
    fn parse_thinking_skipped_when_field_none() {
        // thinking_field = None 时不解析思考链（普通 OpenAI 模型）
        let data = r#"{"choices":[{"delta":{"reasoning_content":"忽略"}}]}"#;
        let events = parse_chunk(data, None);
        assert!(events.is_empty(), "应忽略 reasoning_content: {events:?}");
    }

    #[test]
    fn parse_tool_call_begin() {
        let data = r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_1","function":{"name":"file_read"}}]}}]}"#;
        let events = parse_chunk(data, None);
        assert!(matches!(events[0], Ok(StreamEvent::ToolCallBegin { .. })));
    }

    #[test]
    fn parse_usage_done() {
        let data = r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":50}}"#;
        let events = parse_chunk(data, None);
        assert!(matches!(events[0], Ok(StreamEvent::Done { .. })));
    }

    #[test]
    fn parse_done_marker() {
        let events = parse_chunk("[DONE]", None);
        assert!(matches!(events[0], Ok(StreamEvent::Done { .. })));
    }
}
