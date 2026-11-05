//! ChatClient — 统一的 OpenAI Chat Completions 兼容协议客户端（手动 reqwest + SSE）
//!
//! 手动 SSE 解析（而非 SDK 强类型 delta），从而能拿到 reasoning_content
//! （GLM/DeepSeek/Kimi 的思考链）、cache 命中等任意字段——delta 是 serde_json::Value，
//! 任意字段都能解析。
//!
//! 【数据流】
//! ```text
//! Provider::stream_generation()
//!   ├─ convert_messages: Message → OpenAI JSON（思考链回传 reasoning_content 等顶层字段）
//!   ├─ reqwest POST {base_url}/chat/completions (stream:true)
//!   ├─ bytes_stream → eventsource → SSE event
//!   └─ ChatStreamParser: delta.{reasoning_content,content,tool_calls} → GenerationEvent
//! ```

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};

use super::{
    ContextMessage, GenerationEvent, GenerationEventStream, Provider, ProviderConfig, ProviderError,
    Role, TokenUsage, ToolDef, normalize_model,
};
use wem_protocol::provider::GenerationOptions;

/// Chat 兼容端点思考链的字段名（delta 解析与 assistant 回传共用）。
/// deepseek/glm/kimi/qwen3 一致的事实标准——内建常量而非配置项，出现别名实现再加配置
const CHAT_THINKING_FIELD: &str = "reasoning_content";

/// 统一的 OpenAI 兼容协议客户端
pub struct ChatClient {
    http: Client,
    api_key: String,
    base_url: String,
    default_model: String,
    max_tokens: u32,
    /// HTTP headers 是否已含 Authorization —— 有则不再自动加 Bearer（Azure 等自定义鉴权）
    has_authorization_header: bool,
    /// 生成选项（思考强度和思考开关；三协议各取所需）
    generation: GenerationOptions,
    /// vision 模型 id 集合（normalize 后）——不在集合内的模型投影时图片降级为文字（防 400）
    vision_models: std::collections::HashSet<String>,
}

impl ChatClient {
    /// 构造：ProviderConfig（端点参数）
    pub fn new(cfg: ProviderConfig) -> Self {
        let ProviderConfig {
            api_key,
            base_url,
            default_model,
            max_tokens,
            http_headers,
            generation,
            vision_models,
            allow_empty_signature: _,
        } = cfg;
        // headers 若含 Authorization，视为用户接管鉴权（Azure api-key 等），不再自动加 Bearer
        let has_authorization_header = http_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"));
        let http = if http_headers.is_empty() {
            Client::new()
        } else {
            let mut headers = reqwest::header::HeaderMap::new();
            for (k, v) in &http_headers {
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
        Self {
            http,
            api_key,
            base_url,
            default_model,
            max_tokens,
            has_authorization_header,
            generation,
            vision_models,
        }
    }

    /// 给请求加 Authorization Bearer，除非：
    /// - api_key 为空（ollama/vLLM 等本地 provider 不需要 key，发空 Bearer 会被严格网关 401）
    /// - http_headers 已含 Authorization（用户接管鉴权，避免同名 header 冲突）
    fn auth_req(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if !self.has_authorization_header && !self.api_key.is_empty() {
            req.header("Authorization", format!("Bearer {}", self.api_key))
        } else {
            req
        }
    }

    /// 内部 Message → OpenAI Chat messages JSON
    ///
    /// OpenAI 约定：system 作为 messages 第一条；tool 结果用 role="tool"；
    /// assistant 工具调用用 tool_calls 数组；思考链按 CHAT_THINKING_FIELD 回传到
    /// assistant 消息顶层字段（工具轮不回传会被 400，见 message.rs 头注释）。
    fn convert_messages(system: &str, messages: &[ContextMessage], vision: bool) -> Vec<Value> {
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
                    // 图片 user 消息延迟到本条消息的全部 tool 消息之后 flush——
                    // OpenAI 严格要求 assistant(tool_calls) 后紧跟全部 tool 消息，
                    // 中间插 user 图片消息会被 400（多工具轮次必踩）
                    let mut deferred_images: Vec<Value> = Vec::new();
                    for block in &msg.content {
                        match block {
                            super::ContentBlock::Text { text } => {
                                out.push(json!({ "role": "user", "content": text }));
                            }
                            super::ContentBlock::Image { path } => {
                                deferred_images.push(chat_image_message(path, vision));
                            }
                            super::ContentBlock::ToolResult {
                                tool_use_id,
                                content,
                                ..
                            } => {
                                // 文字子块拼进 role:tool 的 content（保持字符串形态——
                                // 兼容端点对 tool 消息的 content 数组支持面不明）；
                                // 图片子块拆后续 user 消息发（user 的 image_url 是
                                // 老能力，所有多模态 Chat 模型都认）
                                let text = content
                                    .iter()
                                    .filter_map(|b| match b {
                                        super::ContentBlock::Text { text } => Some(text.as_str()),
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join("");
                                out.push(json!({
                                    "role": "tool",
                                    "tool_call_id": tool_use_id,
                                    "content": text,
                                }));
                                for sub in content {
                                    if let super::ContentBlock::Image { path } = sub {
                                        deferred_images.push(chat_image_message(path, vision));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    out.extend(deferred_images);
                }
                Role::Assistant => {
                    let has_tool = msg
                        .content
                        .iter()
                        .any(|b| matches!(b, super::ContentBlock::ToolUse { .. }));
                    // 思考链回传（deepseek 官方规矩，见 message.rs 头注释）
                    let thinking_text: String = msg
                        .content
                        .iter()
                        .filter_map(|b| match b {
                            super::ContentBlock::Thinking { text, .. } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    let thinking_kv = (!thinking_text.is_empty())
                        .then(|| (CHAT_THINKING_FIELD, json!(thinking_text)));
                    if has_tool {
                        let mut text_parts: Vec<&str> = Vec::new();
                        let mut tool_calls: Vec<Value> = Vec::new();
                        for block in &msg.content {
                            match block {
                                super::ContentBlock::Text { text } => {
                                    text_parts.push(text.as_str())
                                }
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
                        let mut obj = json!({
                            "role": "assistant",
                            "content": if text_parts.is_empty() { Value::Null } else { Value::String(text_parts.join("")) },
                            "tool_calls": tool_calls,
                        });
                        if let Some((k, v)) = thinking_kv {
                            obj[k] = v;
                        }
                        out.push(obj);
                    } else if let Some(t) = msg.text_content() {
                        let mut obj = json!({ "role": "assistant", "content": t });
                        if let Some((k, v)) = thinking_kv {
                            obj[k] = v;
                        }
                        out.push(obj);
                    } else if let Some((k, v)) = thinking_kv {
                        // 纯思考轮（无正文无工具，流被截断时出现）：思考链照样回传，
                        // 断在中间的思考链会让后续工具轮的回传校验失败
                        let mut obj = json!({ "role": "assistant", "content": Value::Null });
                        obj[k] = v;
                        out.push(obj);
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
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.input_schema,
                    }
                })
            })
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
        messages: &[ContextMessage],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&GenerationOptions>,
    ) -> Result<GenerationEventStream, ProviderError> {
        let selected_model = normalize_model(
            model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(self.default_model.as_str()),
        );
        let vision = self.vision_models.contains(&selected_model);
        // 会话级覆盖合流（三级配置：会话 > provider > 全局）
        let options = self.generation.effective(overrides);

        // 同时发 max_tokens（glm/deepseek/kimi 等）与 max_completion_tokens（OpenAI o1/o3 系列只认后者）；
        // 严格忽略未知字段的 provider 会各取所需，互不冲突
        // 局域温度覆盖（provider 配置优先于 agent 层全局温度）
        let temperature = options.temperature.unwrap_or(temperature);
        let mut body = json!({
            "model": selected_model,
            "messages": Self::convert_messages(system, messages, vision),
            "temperature": if temperature > 0.0 { Some(temperature) } else { None },
            "max_tokens": self.max_tokens,
            "max_completion_tokens": self.max_tokens,
            "stream": true,
            // 末尾返回 usage（状态栏 token 统计必需）；glm/deepseek/OpenAI 均支持。
            // 极少数不支持 stream_options 的 provider（部分旧版 vLLM）需后续 capability 驱动降级。
            "stream_options": { "include_usage": true },
            // 请求串行工具调用（对支持该参数的 provider 生效）。注意 deepseek 官方
            // 明说此参数被忽略、恒并行——真正的防线在解析/累积端按 id 分槽
            // （ChatStreamParser + AgentLoop 多槽），不依赖这个开关
            "parallel_tool_calls": false,
        });
        // 思考强度（deepseek 档位 high/max；None = 不发，用服务端默认）
        if let Some(effort) = &options.reasoning_effort {
            body["reasoning_effort"] = json!(effort);
        }
        // 思考开关（deepseek/glm 格式 {"type":"enabled"/"disabled"}；None = 不发用默认）
        if let Some(enabled) = options.thinking_enabled {
            body["thinking"] = json!({ "type": if enabled { "enabled" } else { "disabled" } });
        }
        // tools 仅在非空时插入字段（空时发 "tools": null 会被严格 provider 拒绝）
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
            let retry_after = super::response_retry_after(&resp);
            let body_text = resp.text().await.unwrap_or_default();
            if code == 429 {
                return Err(super::rate_limit_error(retry_after.as_deref()));
            }
            return Err(super::api_error(code, body_text));
        }

        // byte stream → SSE → 解析每个 chunk → GenerationEvent（一个 chunk 可产出多个事件）。
        // 解析器跨 chunk 有状态（tool_calls 的 index→id 映射），用 Mutex 持有
        let parser = std::sync::Mutex::new(ChatStreamParser::new());
        let stream = resp.bytes_stream().eventsource().flat_map(move |result| {
            let events: Vec<Result<GenerationEvent, ProviderError>> = match result {
                Ok(event) => match parser.lock() {
                    Ok(mut p) => p.parse_event(&event.data),
                    Err(_) => vec![Err(ProviderError::StreamParse("parser poisoned".into()))],
                },
                Err(e) => vec![Err(ProviderError::Network(e.to_string()))],
            };
            futures::stream::iter(events)
        });

        Ok(Box::pin(stream))
    }

    /// 非流式调用（ContextManager 摘要用；摘要不走思考，覆盖传 None 由调用方决定）
    async fn complete_chat(
        &self,
        system: &str,
        messages: &[ContextMessage],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&GenerationOptions>,
    ) -> Result<String, ProviderError> {
        let selected_model = normalize_model(
            model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(self.default_model.as_str()),
        );
        let vision = self.vision_models.contains(&selected_model);
        let options = self.generation.effective(overrides);
        let temperature = options.temperature.unwrap_or(temperature);
        let body = json!({
            "model": selected_model,
            "messages": Self::convert_messages(system, messages, vision),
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
            let retry_after = super::response_retry_after(&resp);
            let body_text = resp.text().await.unwrap_or_default();
            if code == 429 {
                return Err(super::rate_limit_error(retry_after.as_deref()));
            }
            return Err(super::api_error(code, body_text));
        }

        let json: Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Serialization(e.to_string()))?;
        Ok(json["choices"]
            .get(0)
            .and_then(|c| c["message"]["content"].as_str())
            .unwrap_or("")
            .to_string())
    }
}

#[async_trait]
impl Provider for ChatClient {
    async fn stream_generation(
        &self,
        system: &str,
        messages: &[ContextMessage],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&GenerationOptions>,
    ) -> Result<GenerationEventStream, ProviderError> {
        self.stream_chat(system, messages, tools, temperature, model, overrides)
            .await
    }

    async fn complete_generation(
        &self,
        system: &str,
        messages: &[ContextMessage],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&GenerationOptions>,
    ) -> Result<String, ProviderError> {
        self.complete_chat(system, messages, temperature, model, overrides)
            .await
    }
}

/// Image 块 → Chat 的 user 消息（image_url 块，data URL 内嵌 base64）。
/// 用户贴图与工具结果图片共用（后者拆相邻 user 消息，见 convert_messages 注释）。
/// 物化失败降级为纯文字提示。
fn chat_image_message(path: &str, vision: bool) -> Value {
    // 非 vision 模型发图会被 400，降级为文字占位（模型仍能从文件读取结果文字部分了解情况）
    if !vision {
        return json!({ "role": "user", "content": super::no_vision_text() });
    }
    match super::read_image_data(path) {
        Ok(img) => json!({
            "role": "user",
            "content": [{
                "type": "image_url",
                "image_url": { "url": img.data_url() },
            }],
        }),
        Err(e) => json!({
            "role": "user",
            "content": super::image_unavailable_text(path, &e),
        }),
    }
}

/// Chat 流式解析器（跨 chunk 有状态）
///
/// 状态的由来：OpenAI 流式格式中 tool_calls[i] 的 id + function.name 只在
/// 该调用的首个 chunk 出现，后续 chunk 只带 index + arguments 片段——
/// 并行多调用时必须记住 index→id 映射，Delta 事件才能带上正确 id，
/// AgentLoop 才能按 id 分槽拼参数（否则参数会串到别的调用上）。
///
/// 关键字段：
/// - choices[].delta.reasoning_content → Thinking（CHAT_THINKING_FIELD）
/// - choices[].delta.content → TextDelta
/// - choices[].delta.tool_calls[] → ToolCallBegin/Delta（Delta 带 id）
/// - choices[].finish_reason == "tool_calls" → ToolCallEnd（id 空 = 全部收口）
/// - usage（include_usage 的末尾 chunk）→ Done
struct ChatStreamParser {
    /// 思考链字段名（CHAT_THINKING_FIELD）
    thinking_key: &'static str,
    /// tool_calls[index] → call id（各调用的首个 chunk 学到）
    tool_ids: std::collections::HashMap<u32, String>,
}

impl ChatStreamParser {
    fn new() -> Self {
        Self {
            thinking_key: CHAT_THINKING_FIELD,
            tool_ids: std::collections::HashMap::new(),
        }
    }

    /// 解析一个 SSE data payload（OpenAI Chat chunk JSON 或 "[DONE]"）→ GenerationEvent 列表
    fn parse_event(&mut self, data: &str) -> Vec<Result<GenerationEvent, ProviderError>> {
        let mut events: Vec<Result<GenerationEvent, ProviderError>> = Vec::new();

        // [DONE] 标记：usage 应已在前一个 chunk 发出；若无则补空 Done
        if data.trim() == "[DONE]" {
            events.push(Ok(GenerationEvent::Done {
                usage: TokenUsage {
                    input_tokens: 0,
                    output_tokens: 0,
                },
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

        // choices
        if let Some(choices) = json["choices"].as_array() {
            for choice in choices {
                let delta = &choice["delta"];

                // 思考链 → Thinking
                if let Some(t) = delta[self.thinking_key].as_str()
                    && !t.is_empty()
                {
                    events.push(Ok(GenerationEvent::ThinkingDelta {
                        text: t.to_string(),
                    }));
                }

                // 正文 → TextDelta
                if let Some(c) = delta["content"].as_str()
                    && !c.is_empty()
                {
                    events.push(Ok(GenerationEvent::TextDelta {
                        text: c.to_string(),
                    }));
                }

                // 工具调用增量
                if let Some(tcs) = delta["tool_calls"].as_array() {
                    for tc in tcs {
                        let index = tc["index"].as_u64().unwrap_or(0) as u32;
                        // id + function.name 同时出现 → 新调用开始（学习 index→id）
                        if let Some(id) = tc["id"].as_str()
                            && let Some(name) = tc["function"]["name"].as_str()
                        {
                            self.tool_ids.insert(index, id.to_string());
                            events.push(Ok(GenerationEvent::ToolCallBegin {
                                id: id.to_string(),
                                name: name.to_string(),
                            }));
                        }
                        // function.arguments 片段 → ToolCallDelta（id 查映射，并行调用不串槽）
                        if let Some(args) = tc["function"]["arguments"].as_str()
                            && !args.is_empty()
                        {
                            events.push(Ok(GenerationEvent::ToolCallDelta {
                                id: self.tool_ids.get(&index).cloned().unwrap_or_default(),
                                args_json: args.to_string(),
                            }));
                        }
                    }
                }

                // finish_reason
                if let Some(fr) = choice["finish_reason"].as_str()
                    && fr == "tool_calls"
                {
                    events.push(Ok(GenerationEvent::ToolCallEnd { id: String::new() }));
                }
            }
        }

        // usage（include_usage 的末尾 chunk，choices 可能为空）
        if let Some(u) = json.get("usage")
            && !u.is_null()
        {
            events.push(Ok(GenerationEvent::Done {
                usage: TokenUsage {
                    input_tokens: u["prompt_tokens"].as_u64().unwrap_or(0) as u32,
                    output_tokens: u["completion_tokens"].as_u64().unwrap_or(0) as u32,
                },
            }));
        }

        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::provider::ContentBlock;

    #[test]
    fn parse_text_delta() {
        let data = r#"{"choices":[{"delta":{"content":"hello"}}]}"#;
        let events = ChatStreamParser::new().parse_event(data);
        assert!(matches!(events[0], Ok(GenerationEvent::TextDelta { .. })));
    }

    #[test]
    fn parse_reasoning_content() {
        // GLM/DeepSeek 思考链：reasoning_content（事实标准字段名）
        let data = r#"{"choices":[{"delta":{"reasoning_content":"思考中..."}}]}"#;
        let events = ChatStreamParser::new().parse_event(data);
        assert!(matches!(
            events[0],
            Ok(GenerationEvent::ThinkingDelta { .. })
        ));
    }

    #[test]
    fn parse_tool_call_begin() {
        let data = r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_1","function":{"name":"file_read"}}]}}]}"#;
        let events = ChatStreamParser::new().parse_event(data);
        assert!(matches!(
            events[0],
            Ok(GenerationEvent::ToolCallBegin { .. })
        ));
    }

    #[test]
    fn parse_usage_done() {
        let data = r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":50}}"#;
        let events = ChatStreamParser::new().parse_event(data);
        assert!(matches!(events[0], Ok(GenerationEvent::Done { .. })));
    }

    #[test]
    fn parse_done_marker() {
        let events = ChatStreamParser::new().parse_event("[DONE]");
        assert!(matches!(events[0], Ok(GenerationEvent::Done { .. })));
    }

    #[test]
    fn parallel_tool_calls_routed_by_index() {
        // 并行两调用（deepseek 恒并行场景）：id 只在首 chunk 出现，
        // 后续 arguments 片段按 index 路由到正确 id，不串槽
        let mut p = ChatStreamParser::new();
        let begin = p.parse_event(
            r#"{"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_a","function":{"name":"file_read","arguments":""}},
                {"index":1,"id":"call_b","function":{"name":"grep","arguments":""}}
            ]}}]}"#,
        );
        assert_eq!(begin.len(), 2);
        // 两调用的参数片段交错到达
        let d1 = p.parse_event(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"pa"}}]}}]}"#,
        );
        let d2 = p.parse_event(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{\"q\""}}]}}]}"#,
        );
        let d3 = p.parse_event(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.rs\"}"}}]}}]}"#,
        );
        let delta_id = |e: &Result<GenerationEvent, ProviderError>| match e {
            Ok(GenerationEvent::ToolCallDelta { id, .. }) => id.clone(),
            _ => String::new(),
        };
        assert_eq!(delta_id(&d1[0]), "call_a");
        assert_eq!(delta_id(&d2[0]), "call_b");
        assert_eq!(delta_id(&d3[0]), "call_a");
    }

    #[test]
    fn convert_thinking_roundtrip() {
        // 工具轮 assistant（含思考）→ 回传 reasoning_content 顶层字段（deepseek 官方规矩）
        use crate::agent::provider::ContentBlock;
        let msgs = vec![ContextMessage {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    text: "需要先读文件".into(),
                    signature: None,
                },
                ContentBlock::ToolUse {
                    id: "call_1".into(),
                    name: "file_read".into(),
                    input: serde_json::json!({"path":"a.rs"}),
                },
            ],
        }];
        let out = ChatClient::convert_messages("sys", &msgs, false);
        assert_eq!(out[1]["reasoning_content"], "需要先读文件");
        assert_eq!(out[1]["tool_calls"][0]["id"], "call_1");
    }

    #[test]
    fn image_projection_vision_on_off() {
        let path = crate::agent::provider::test_support::write_test_png("wem_test_chat.png");
        let msgs = vec![ContextMessage {
            role: Role::User,
            content: vec![crate::agent::provider::ContentBlock::Image { path: path.clone() }],
        }];
        // vision=true：content 数组 + image_url 块（data URL 内嵌 base64）
        let on = ChatClient::convert_messages("sys", &msgs, true);
        assert_eq!(on[1]["content"][0]["type"], "image_url");
        assert!(
            on[1]["content"][0]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        // vision=false：降级文字占位（纯文本模型收图会 400）
        let off = ChatClient::convert_messages("sys", &msgs, false);
        assert_eq!(
            off[1]["content"].as_str().unwrap(),
            "[image omitted: this model has no vision support]"
        );
    }

    #[test]
    fn tool_result_image_split_to_user_message() {
        // 工具结果里的图片：文字进 role:tool（字符串），图拆相邻 user 消息发
        let path = crate::agent::provider::test_support::write_test_png("wem_test_chat_tool.png");
        let msgs = vec![ContextMessage {
            role: Role::User,
            content: vec![crate::agent::provider::ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: vec![
                    crate::agent::provider::ContentBlock::Text {
                        text: "(image: a.png, 0.1 KB)".into(),
                    },
                    crate::agent::provider::ContentBlock::Image { path: path.clone() },
                ],
                is_error: false,
            }],
        }];
        let out = ChatClient::convert_messages("sys", &msgs, true);
        assert_eq!(out[1]["role"], "tool");
        assert_eq!(out[1]["tool_call_id"], "call_1");
        assert_eq!(
            out[1]["content"].as_str().unwrap(),
            "(image: a.png, 0.1 KB)"
        );
        assert_eq!(out[2]["content"][0]["type"], "image_url");
    }

    #[test]
    fn multi_tool_round_images_flush_after_all_tools() {
        // 同一轮双工具结果（配对铁律：合并在一条 user 消息），第一个带图：
        // 图片消息必须排在全部 tool 消息之后——OpenAI 严格校验 assistant(tool_calls)
        // 后紧跟 tool 消息，中间插 user 会 400
        let path = crate::agent::provider::test_support::write_test_png("wem_test_chat_multi.png");
        let msgs = vec![ContextMessage {
            role: Role::User,
            content: vec![
                ContentBlock::ToolResult {
                    tool_use_id: "call_a".into(),
                    content: vec![
                        ContentBlock::Text {
                            text: "read image".into(),
                        },
                        ContentBlock::Image { path },
                    ],
                    is_error: false,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "call_b".into(),
                    content: vec![ContentBlock::Text {
                        text: "plain".into(),
                    }],
                    is_error: false,
                },
            ],
        }];
        let out = ChatClient::convert_messages("sys", &msgs, true);
        assert_eq!(out[1]["role"], "tool");
        assert_eq!(out[1]["tool_call_id"], "call_a");
        assert_eq!(out[2]["role"], "tool");
        assert_eq!(out[2]["tool_call_id"], "call_b");
        assert_eq!(out[3]["role"], "user");
        assert_eq!(out[3]["content"][0]["type"], "image_url");
    }
}
