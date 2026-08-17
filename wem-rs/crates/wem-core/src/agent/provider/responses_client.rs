//! ResponsesClient — OpenAI Responses API（`/responses`）客户端
//!
//! 对标 Codex 的 `WireApi::Responses`（Codex 新版已废弃 `chat` wire，仅剩 Responses）。
//! deepseek 官方同样提供 `/responses` 端点（实测返回标准 Responses 协议），默认走它。
//!
//! 【为什么单独客户端 —— 与 Chat Completions 的差异】
//! - 消息模型：`input` 数组，`function_call` / `function_call_output` 是**独立的顶层 item**（无 role 字段），
//!   工具结果通过 `call_id` 与上一轮 `function_call` 配对（由消息序列保证紧跟）。
//! - 工具调用：流式 `response.function_call_arguments.delta`；完整参数在 `response.output_item.done` 里。
//! - reasoning：`response.reasoning_text.delta`（deepseek）或 `response.reasoning_summary_text.delta`（OpenAI 官方）——
//!   统一解析为 `StreamEvent::Thinking`，无需 thinking_field 配置（Responses 协议标准化了 reasoning 事件）。
//! - usage：`response.completed` / `response.incomplete` 事件里的 `response.usage`（两者都带完整对象）。
//!
//! 【deepseek Responses 兼容性（官方文档，2026-08）】
//! - **无状态**：`previous_response_id` / `conversation` / `store` / `truncation` 全不支持；
//!   输入超窗直接 400（无服务端截断）——**压缩预判（ContextManager 85% 阈值）是唯一防线**
//! - `parallel_tool_calls` 被忽略，**恒并行**——并行多调用必须按 `item_id` 分槽累积
//! - 思考链回传：`{type:"reasoning", content:[{type:"reasoning_text"}]}` 明文支持
//!   （`summary` / `encrypted_content` 不支持）；`reasoning.effort` 支持
//! - 流以 `response.completed` / `incomplete` / `failed` 结束，**无 `data: [DONE]`**
//! - `instructions` 支持（作为第一条 system 消息）——Wem 直接在 input 首条发 system，等价
//! - 模型：仅 `deepseek-v4-flash`（v4-pro 官方称 2026-08 初支持）
//! - 不支持的参数静默忽略，不报错
//!
//! 【协议屏蔽】
//! 上层（AgentLoop / Session / TUI）只依赖 `Provider` trait + `StreamEvent`，完全无感底层是
//! Responses / Chat / Anthropic 中的哪一种 —— 本客户端就是 wire 差异的收敛点（用户要求）。

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};

use super::{ContentBlock, Message, Provider, ProviderError, Role, StreamEvent, StreamResult, TokenUsage, ToolDef, normalize_model};
use wem_protocol::provider::RequestOptions;

/// OpenAI Responses API 客户端
pub struct ResponsesClient {
    http: Client,
    api_key: String,
    /// base_url（如 `https://api.deepseek.com`）；endpoint = {base_url}/responses
    base_url: String,
    /// 端点默认模型（实际由 session model 经路由层覆盖）
    model: String,
    max_tokens: u32,
    /// custom_headers 是否已含 Authorization —— 有则不再自动加 Bearer（Azure 等自定义鉴权）
    has_custom_auth: bool,
    /// 请求选项（Responses 只用 reasoning_effort；无思考开关，由 effort 控制）
    options: RequestOptions,
}

impl ResponsesClient {
    /// 构造：api_key + base_url + model + 自定义 headers + 请求选项
    pub fn new(
        api_key: String,
        base_url: String,
        model: String,
        max_tokens: u32,
        custom_headers: &std::collections::HashMap<String, String>,
        options: RequestOptions,
    ) -> Self {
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
        Self { http, api_key, base_url, model, max_tokens, has_custom_auth, options }
    }

    /// 加 Authorization Bearer（api_key 为空 / custom_headers 已接管鉴权时不加）
    fn auth_req(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if !self.has_custom_auth && !self.api_key.is_empty() {
            req.header("Authorization", format!("Bearer {}", self.api_key))
        } else {
            req
        }
    }

    /// 内部 Message → Responses API `input` 数组
    ///
    /// 关键约定：
    /// - system 作为 input 第一条
    /// - 思考链是独立顶层 item `{"type":"reasoning", ...}`，明文回传
    ///   （deepseek 官方支持；Codex 每轮回传，让模型延续上一轮思考）
    /// - 工具调用是独立顶层 item `{"type":"function_call", ...}`（无 role）
    /// - 工具结果是独立顶层 item `{"type":"function_call_output", "call_id":..., ...}`（无 role），
    ///   必须紧跟对应的 function_call（消息序列天然保证）；is_error 时 output 加 `Error: ` 前缀
    ///   （Responses 协议无 is_error 字段，官方推荐在 output 里带错误标记）。
    fn convert_messages(system: &str, messages: &[Message]) -> Vec<Value> {
        let mut out = vec![json!({ "role": "system", "content": system })];
        for msg in messages {
            match msg.role {
                Role::System => {
                    // 已有顶层 system，额外的 system 消息也并入（不合并，保序）
                    if let Some(t) = msg.text_content() {
                        out.push(json!({ "role": "system", "content": t }));
                    }
                }
                Role::User => {
                    for block in &msg.content {
                        match block {
                            ContentBlock::Text { text } => {
                                out.push(json!({
                                    "role": "user",
                                    "content": [{ "type": "input_text", "text": text }],
                                }));
                            }
                            ContentBlock::ToolResult { tool_use_id, content, is_error } => {
                                let output = if *is_error {
                                    format!("Error: {}", content)
                                } else {
                                    content.clone()
                                };
                                out.push(json!({
                                    "type": "function_call_output",
                                    "call_id": tool_use_id,
                                    "output": output,
                                }));
                            }
                            _ => {}
                        }
                    }
                }
                Role::Assistant => {
                    for block in &msg.content {
                        match block {
                            // 思考链 item 在正文/function_call 之前（模型输出顺序），
                            // 服务端归并到相邻 assistant 消息
                            ContentBlock::Thinking { text } => {
                                out.push(json!({
                                    "type": "reasoning",
                                    "content": [{ "type": "reasoning_text", "text": text }],
                                }));
                            }
                            ContentBlock::Text { text } => {
                                out.push(json!({
                                    "role": "assistant",
                                    "content": [{ "type": "output_text", "text": text }],
                                }));
                            }
                            ContentBlock::ToolUse { id, name, input } => {
                                out.push(json!({
                                    "type": "function_call",
                                    "call_id": id,
                                    "name": name,
                                    "arguments": input.to_string(),
                                }));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        out
    }

    /// ToolDef → Responses API tools JSON（`{type:function, name, description, parameters}`）
    fn convert_tools(tools: &[ToolDef]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.input_schema,
            }))
            .collect()
    }

    /// endpoint：{base_url}/responses（deepseek 实测 `/responses` 与 `/v1/responses` 均有效）
    fn endpoint(&self) -> String {
        format!("{}/responses", self.base_url.trim_end_matches('/'))
    }

    /// 流式调用核心：POST + SSE 解析
    async fn stream_responses(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<StreamResult, ProviderError> {
        let selected_model = normalize_model(model.filter(|m| !m.trim().is_empty()).unwrap_or(self.model.as_str()));

        let mut body = json!({
            "model": selected_model,
            "input": Self::convert_messages(system, messages),
            "temperature": effective_temperature(temperature, &self.options),
            // Responses API 的 token 上限字段（非 Chat 的 max_tokens）
            "max_output_tokens": self.max_tokens,
            "stream": true,
            // 请求串行工具调用（对支持该参数的 provider 生效）。deepseek 官方明说
            // 此参数被忽略、恒并行——真正的防线在累积端按 item_id 分槽
            "parallel_tool_calls": false,
        });
        // 思考强度投影为 reasoning.effort（deepseek 支持 effort；summary 不支持不生成）
        if let Some(effort) = &self.options.reasoning_effort {
            body["reasoning"] = json!({ "effort": effort });
        }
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

        // byte stream → SSE → 每个 data 解析成 StreamEvent（一个事件可产出多个事件）
        let stream = resp
            .bytes_stream()
            .eventsource()
            .flat_map(|result| {
                let events: Vec<Result<StreamEvent, ProviderError>> = match result {
                    Ok(event) => parse_stream_event(&event.data),
                    Err(e) => vec![Err(ProviderError::StreamParse(e.to_string()))],
                };
                futures::stream::iter(events)
            });

        Ok(Box::pin(stream))
    }

    /// 非流式调用（ContextManager 摘要用）：拼接 output 里所有 output_text
    async fn complete_responses(
        &self,
        system: &str,
        messages: &[Message],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<String, ProviderError> {
        let selected_model = normalize_model(model.filter(|m| !m.trim().is_empty()).unwrap_or(self.model.as_str()));
        let body = json!({
            "model": selected_model,
            "input": Self::convert_messages(system, messages),
            "temperature": effective_temperature(temperature, &self.options),
            "max_output_tokens": self.max_tokens,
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
            if code == 429 {
                return Err(ProviderError::RateLimited { retry_after_ms: Some(5000) });
            }
            return Err(ProviderError::Api { status: code, message: body_text });
        }

        let json: Value = resp.json().await.map_err(|e| ProviderError::Serialization(e.to_string()))?;
        let text = json["output"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item["content"].as_array())
                    .flatten()
                    .filter_map(|part| {
                        if part["type"].as_str() == Some("output_text") {
                            part["text"].as_str()
                        } else {
                            None
                        }
                    })
                    .collect::<String>()
            })
            .unwrap_or_default();
        Ok(text)
    }
}

#[async_trait]
impl Provider for ResponsesClient {
    async fn stream(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<StreamResult, ProviderError> {
        self.stream_responses(system, messages, tools, temperature, model).await
    }

    async fn complete(
        &self,
        system: &str,
        messages: &[Message],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<String, ProviderError> {
        self.complete_responses(system, messages, temperature, model).await
    }
}

/// 局域温度覆盖：provider 配置（RequestOptions.temperature）优先于 agent 层全局温度
fn effective_temperature(agent_value: f32, options: &RequestOptions) -> Option<f32> {
    let t = options.temperature.unwrap_or(agent_value);
    (t > 0.0).then_some(t)
}

/// 解析一个 SSE data（Responses API 流式事件 JSON）→ StreamEvent 列表
///
/// 处理的事件类型（deepseek 实测返回，标准 Responses 协议）：
/// - `response.reasoning_text.delta` / `response.reasoning_summary_text.delta` → Thinking
/// - `response.output_text.delta` → TextDelta
/// - `response.output_item.added`（item.type=function_call）→ ToolCallBegin（id = item.call_id）
/// - `response.function_call_arguments.delta` → ToolCallDelta
/// - `response.output_item.done`（item.type=function_call）→ ToolCallEnd
/// - `response.completed` → Done（usage 在 response.usage）
/// - `response.failed` → Err
/// - 其余（response.created / in_progress / content_part.* 等）忽略
fn parse_stream_event(data: &str) -> Vec<Result<StreamEvent, ProviderError>> {
    let mut events: Vec<Result<StreamEvent, ProviderError>> = Vec::new();

    let json: Value = match serde_json::from_str(data) {
        Ok(v) => v,
        Err(e) => {
            events.push(Err(ProviderError::StreamParse(format!("chunk parse failed: {e}"))));
            return events;
        }
    };

    let kind = json["type"].as_str().unwrap_or("");
    match kind {
        // ── 思考链（deepseek 用 reasoning_text.delta；OpenAI 官方用 reasoning_summary_text.delta）──
        "response.reasoning_text.delta" | "response.reasoning_summary_text.delta" => {
            if let Some(delta) = json["delta"].as_str()
                && !delta.is_empty() {
                    events.push(Ok(StreamEvent::Thinking { text: delta.to_string() }));
                }
        }
        // ── 正文 ──
        // 注意：正文增量在 `delta` 字段（OpenAI/DeepSeek Responses 协议统一如此，
        // 与 reasoning_text.delta 同构）——不能用 `text`，否则默认 provider 无文本输出。
        "response.output_text.delta" => {
            if let Some(delta) = json["delta"].as_str()
                && !delta.is_empty() {
                    events.push(Ok(StreamEvent::TextDelta { text: delta.to_string() }));
                }
        }
        // ── 工具调用开始：output_item.added 且 item.type=function_call ──
        "response.output_item.added" => {
            if json["item"]["type"].as_str() == Some("function_call")
                && let (Some(id), Some(name)) = (
                    json["item"]["call_id"].as_str(),
                    json["item"]["name"].as_str(),
                ) {
                    events.push(Ok(StreamEvent::ToolCallBegin {
                        id: id.to_string(),
                        name: name.to_string(),
                    }));
                }
        }
        // ── 工具参数增量（item_id 标识归属的 function_call，并行多调用靠它分槽）──
        "response.function_call_arguments.delta" => {
            if let Some(delta) = json["delta"].as_str()
                && !delta.is_empty() {
                    events.push(Ok(StreamEvent::ToolCallDelta {
                        id: json["item_id"].as_str().unwrap_or_default().to_string(),
                        args_json: delta.to_string(),
                    }));
                }
        }
        // ── 工具调用结束：output_item.done 且 item.type=function_call ──
        "response.output_item.done" => {
            if json["item"]["type"].as_str() == Some("function_call")
                && let Some(id) = json["item"]["call_id"].as_str() {
                    events.push(Ok(StreamEvent::ToolCallEnd { id: id.to_string() }));
                }
        }
        // ── 响应完成（usage 在 response.usage）──
        "response.completed" => {
            let usage = &json["response"]["usage"];
            events.push(Ok(StreamEvent::Done {
                usage: TokenUsage {
                    input_tokens: usage["input_tokens"].as_u64().unwrap_or(0) as u32,
                    output_tokens: usage["output_tokens"].as_u64().unwrap_or(0) as u32,
                },
            }));
        }
        // ── 响应被截断（max_output_tokens 等）：正常结束，避免循环挂起。
        //    incomplete 同样携带完整 response 对象（deepseek 官方文档），usage 照常解析 ──
        "response.incomplete" => {
            let usage = &json["response"]["usage"];
            events.push(Ok(StreamEvent::Done {
                usage: TokenUsage {
                    input_tokens: usage["input_tokens"].as_u64().unwrap_or(0) as u32,
                    output_tokens: usage["output_tokens"].as_u64().unwrap_or(0) as u32,
                },
            }));
        }
        // ── 失败 ──
        "response.failed" => {
            let message = json["response"]["error"]["message"]
                .as_str()
                .unwrap_or("response.failed");
            events.push(Err(ProviderError::Api { status: 0, message: message.to_string() }));
        }
        _ => {} // 忽略创建/进行中/内容块等事件
    }

    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convert_user_and_system() {
        let system = "sys";
        let msgs = vec![Message::user("你好")];
        let input = ResponsesClient::convert_messages(system, &msgs);
        assert_eq!(input[0], json!({ "role": "system", "content": "sys" }));
        assert_eq!(
            input[1],
            json!({ "role": "user", "content": [{ "type": "input_text", "text": "你好" }] })
        );
    }

    #[test]
    fn convert_tool_call_and_result() {
        // assistant 的工具调用 + 下一条 user 的工具结果
        let msgs = vec![
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "call_01".into(),
                    name: "get_weather".into(),
                    input: json!({ "city": "Beijing" }),
                }],
            },
            Message::tool_result("call_01".into(), "sunny".into(), false),
        ];
        let input = ResponsesClient::convert_messages("sys", &msgs);
        assert_eq!(
            input[1],
            json!({
                "type": "function_call",
                "call_id": "call_01",
                "name": "get_weather",
                "arguments": r#"{"city":"Beijing"}"#,
            })
        );
        assert_eq!(
            input[2],
            json!({ "type": "function_call_output", "call_id": "call_01", "output": "sunny" })
        );
    }

    #[test]
    fn convert_error_result_prefixes_error() {
        let msgs = vec![Message::tool_result("call_02".into(), "boom".into(), true)];
        let input = ResponsesClient::convert_messages("sys", &msgs);
        assert_eq!(
            input[1]["output"],
            Value::String("Error: boom".into()),
            "is_error 结果需带 Error 前缀（Responses 协议无 is_error 字段）"
        );
    }

    #[test]
    fn parse_reasoning_delta() {
        let data = r#"{"type":"response.reasoning_text.delta","delta":"思考中","item_id":"x"}"#;
        let events = parse_stream_event(data);
        assert!(matches!(events[0], Ok(StreamEvent::Thinking { .. })));
    }

    #[test]
    fn parse_text_delta() {
        // 正文增量在 `delta` 字段（OpenAI/DeepSeek 协议），不在 `text`
        let data = r#"{"type":"response.output_text.delta","delta":"hello","item_id":"x"}"#;
        let events = parse_stream_event(data);
        assert!(matches!(&events[0], Ok(StreamEvent::TextDelta { text }) if text == "hello"));
    }

    #[test]
    fn parse_text_delta_ignores_wrong_field() {
        // 用 `text` 字段（旧错误实现）应解析不到正文
        let data = r#"{"type":"response.output_text.delta","text":"nope","item_id":"x"}"#;
        let events = parse_stream_event(data);
        assert!(events.is_empty(), "错误字段不应产生 TextDelta: {events:?}");
    }

    #[test]
    fn parse_function_call_added_and_done() {
        let added = r#"{"type":"response.output_item.added","item":{"type":"function_call","call_id":"call_00_abc","name":"get_weather","arguments":""}}"#;
        let events = parse_stream_event(added);
        assert!(matches!(&events[0], Ok(StreamEvent::ToolCallBegin { id, name })
            if id.as_str() == "call_00_abc" && name.as_str() == "get_weather"));

        let done = r#"{"type":"response.output_item.done","item":{"type":"function_call","call_id":"call_00_abc","name":"get_weather","arguments":"{}"}}"#;
        let events = parse_stream_event(done);
        assert!(matches!(&events[0], Ok(StreamEvent::ToolCallEnd { id }) if id.as_str() == "call_00_abc"));
    }

    #[test]
    fn parse_args_delta() {
        let data = r#"{"type":"response.function_call_arguments.delta","delta":"{\"city\":","item_id":"x"}"#;
        let events = parse_stream_event(data);
        assert!(matches!(&events[0], Ok(StreamEvent::ToolCallDelta { args_json, .. })
            if args_json.as_str() == r#"{"city":"#));
    }

    #[test]
    fn parse_completed_usage() {
        let data = r#"{"type":"response.completed","response":{"usage":{"input_tokens":100,"output_tokens":50,"total_tokens":150}}}"#;
        let events = parse_stream_event(data);
        assert!(matches!(&events[0], Ok(StreamEvent::Done { usage })
            if usage.input_tokens == 100 && usage.output_tokens == 50));
    }

    #[test]
    fn parse_incomplete_usage() {
        // incomplete（max_output_tokens 截断）同样带 usage（deepseek 官方文档）
        let data = r#"{"type":"response.incomplete","response":{"usage":{"input_tokens":80,"output_tokens":40}}}"#;
        let events = parse_stream_event(data);
        assert!(matches!(&events[0], Ok(StreamEvent::Done { usage })
            if usage.input_tokens == 80 && usage.output_tokens == 40));
    }

    #[test]
    fn parse_args_delta_routes_by_item_id() {
        // 并行多调用：arguments.delta 靠 item_id 标识归属（deepseek 恒并行场景）
        let data = r#"{"type":"response.function_call_arguments.delta","item_id":"fc_2","delta":"{\"pa"}"#;
        let events = parse_stream_event(data);
        assert!(matches!(&events[0], Ok(StreamEvent::ToolCallDelta { id, args_json })
            if id == "fc_2" && args_json == "{\"pa"));
    }

    #[test]
    fn convert_thinking_to_reasoning_item() {
        // 思考链 → 独立 reasoning item 明文回传（deepseek 支持，Codex 同款格式）
        let msgs = vec![Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking { text: "需要先读文件".into() },
                ContentBlock::ToolUse { id: "call_1".into(), name: "file_read".into(), input: serde_json::json!({"path":"a.rs"}) },
            ],
        }];
        let out = ResponsesClient::convert_messages("sys", &msgs);
        assert_eq!(out[1]["type"], "reasoning");
        assert_eq!(out[1]["content"][0]["type"], "reasoning_text");
        assert_eq!(out[1]["content"][0]["text"], "需要先读文件");
        assert_eq!(out[2]["type"], "function_call");
    }

    #[test]
    fn parse_failed() {
        let data = r#"{"type":"response.failed","response":{"error":{"message":"boom"}}}"#;
        let events = parse_stream_event(data);
        assert!(matches!(events[0], Err(ProviderError::Api { .. })));
    }

    #[test]
    fn parse_ignores_meta_events() {
        for data in [
            r#"{"type":"response.created","response":{}}"#,
            r#"{"type":"response.in_progress"}"#,
            r#"{"type":"response.content_part.added"}"#,
        ] {
            let events = parse_stream_event(data);
            assert!(events.is_empty(), "meta 事件应被忽略: {data}");
        }
    }
}
