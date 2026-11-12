//! ResponsesClient — OpenAI Responses API（/responses）客户端
//!
//! 对标 Codex 的 WireApi::Responses（Codex 新版已废弃 chat wire，仅剩 Responses）。
//! deepseek 官方同样提供 /responses 端点（实测返回标准 Responses 协议），默认走它。
//!
//! 【为什么单独客户端 —— 与 Chat Completions 的差异】
//! - 消息模型：input 数组，function_call / function_call_output 是独立的顶层 item（无 role 字段），
//!   工具结果通过 call_id 与上一轮 function_call 配对（由消息序列保证紧跟）。
//! - 工具调用：流式 response.function_call_arguments.delta；完整参数在 response.output_item.done 里。
//! - reasoning：response.reasoning_text.delta（deepseek）或 response.reasoning_summary_text.delta（OpenAI 官方）——
//!   统一解析为 GenerationEvent::Thinking（Responses 协议标准化了 reasoning 事件，无字段名分歧）
//! - usage：response.completed / response.incomplete 事件里的 response.usage（两者都带完整对象）。
//!
//! 【deepseek Responses 兼容性（官方文档，2026-08）】
//! - 无状态：previous_response_id / conversation / store / truncation 全不支持；
//!   输入超窗直接 400（无服务端截断）——压缩预判（ContextManager 85% 阈值）是唯一防线
//! - parallel_tool_calls 被忽略，恒并行——并行多调用必须按 item_id 分槽累积
//! - 思考链回传：{type:"reasoning", content:[{type:"reasoning_text"}]} 明文支持
//!   （summary / encrypted_content 不支持）；reasoning.effort 支持
//! - 流以 response.completed / incomplete / failed 结束；deepseek 官方参考写明末尾
//!   还会补一个 data: [DONE]（OpenAI 官方没有）——解析器对它忽略，终端事件才是权威收尾
//! - instructions 支持（作为第一条 system 消息）——Wem 直接在 input 首条发 system，等价
//! - 模型：deepseek-flash（旧名 deepseek-v4-flash 仍接受）、deepseek-v4-pro
//! - 不支持的参数静默忽略，不报错
//!
//! 【协议屏蔽】
//! 上层（AgentLoop / Session / TUI）只依赖 Provider trait + GenerationEvent，完全无感底层是
//! Responses / Chat / Anthropic 中的哪一种 —— 本客户端就是 wire 差异的收敛点（用户要求）。

use std::collections::HashMap;

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};

use super::{
    ContentBlock, ContextMessage, GenerationEvent, GenerationEventStream, Provider, ProviderConfig,
    ProviderError, Role, TokenUsage, ToolDef, normalize_model,
};

/// OpenAI Responses API 客户端
pub struct ResponsesClient {
    http: Client,
    config: ProviderConfig,
    /// HTTP headers 是否已含 Authorization —— 有则不再自动加 Bearer（Azure 等自定义鉴权）
    has_authorization_header: bool,
}

impl ResponsesClient {
    /// 构造：ProviderConfig（端点参数）
    pub fn new(cfg: ProviderConfig) -> Self {
        let has_authorization_header = cfg
            .http_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"));
        let http = super::http::shared_client().clone();
        Self {
            http,
            config: cfg,
            has_authorization_header,
        }
    }

    /// 加 Authorization Bearer（api_key 为空 / http_headers 已接管鉴权时不加）
    fn auth_req(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let req = super::http::apply_headers(req, &self.config.http_headers);
        if !self.has_authorization_header && !self.config.api_key.is_empty() {
            req.header("Authorization", format!("Bearer {}", self.config.api_key))
        } else {
            req
        }
    }

    /// 内部 Message → Responses API input 数组
    ///
    /// 关键约定：
    /// - system 作为 input 第一条
    /// - 思考链是独立顶层 item {"type":"reasoning", ...}，明文回传
    ///   （deepseek 官方支持；Codex 每轮回传，让模型延续上一轮思考）
    /// - 工具调用是独立顶层 item {"type":"function_call", ...}（无 role）
    /// - 工具结果是独立顶层 item {"type":"function_call_output", "call_id":..., ...}（无 role），
    ///   必须紧跟对应的 function_call（消息序列天然保证）；is_error 时 output 加 Error: 前缀
    ///   （Responses 协议无 is_error 字段，官方推荐在 output 里带错误标记）
    /// - 图片：input_image 只能挂在 user message 上，工具结果图片拆相邻 user 消息发
    ///   （function_call_output 的 output 是纯字符串，塞不进图）
    fn convert_messages(system: &str, messages: &[ContextMessage], vision: bool) -> Vec<Value> {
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
                    // 图片 user 消息延迟到本条消息的全部 function_call_output 之后
                    // flush——output 必须紧跟对应的 function_call（头注释的相邻不变量），
                    // 中间插 user 图片消息会破坏相邻性（多工具轮次必踩）
                    let mut deferred_images: Vec<Value> = Vec::new();
                    for block in &msg.content {
                        match block {
                            ContentBlock::Text { text } => {
                                out.push(json!({
                                    "role": "user",
                                    "content": [{ "type": "input_text", "text": text }],
                                }));
                            }
                            ContentBlock::Image { path } => {
                                deferred_images.push(responses_image_message(path, vision));
                            }
                            ContentBlock::ToolResult {
                                tool_use_id,
                                content,
                                is_error,
                            } => {
                                // 文字子块拼进 output（纯字符串）；图片子块拆后续
                                // user 消息发（见函数头注释）
                                let mut text = content
                                    .iter()
                                    .filter_map(|b| match b {
                                        ContentBlock::Text { text } => Some(text.as_str()),
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join("");
                                if *is_error {
                                    text = format!("Error: {text}");
                                }
                                out.push(json!({
                                    "type": "function_call_output",
                                    "call_id": tool_use_id,
                                    "output": text,
                                }));
                                for sub in content {
                                    if let ContentBlock::Image { path } = sub {
                                        deferred_images.push(responses_image_message(path, vision));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    out.extend(deferred_images);
                }
                Role::Assistant => {
                    for block in &msg.content {
                        match block {
                            // 思考链 item 在正文/function_call 之前（模型输出顺序），
                            // 服务端归并到相邻 assistant 消息
                            ContentBlock::Thinking { text, .. } => {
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

    /// ToolDef → Responses API tools JSON（{type:function, name, description, parameters}）
    fn convert_tools(tools: &[ToolDef]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                })
            })
            .collect()
    }

    /// endpoint：{base_url}/responses（deepseek 实测 /responses 与 /v1/responses 均有效）
    fn endpoint(&self) -> String {
        format!("{}/responses", self.config.base_url.trim_end_matches('/'))
    }

    /// 流式调用核心：POST + SSE 解析
    async fn stream_responses(
        &self,
        system: &str,
        messages: &[ContextMessage],
        tools: &[ToolDef],
    ) -> Result<GenerationEventStream, ProviderError> {
        let selected_model = normalize_model(&self.config.model);
        let vision = self.config.vision_models.contains(&selected_model);

        let mut body = json!({
            "model": selected_model,
            "input": Self::convert_messages(system, messages, vision),
            "temperature": self.config.temperature.filter(|temperature| *temperature > 0.0),
            // Responses API 的 token 上限字段（非 Chat 的 max_tokens）
            "max_output_tokens": self.config.max_tokens,
            "stream": true,
            // 请求串行工具调用（对支持该参数的 provider 生效）。deepseek 官方明说
            // 此参数被忽略、恒并行——真正的防线在累积端按 item_id 分槽
            "parallel_tool_calls": false,
        });
        // 思考强度投影为 reasoning.effort（deepseek 支持 effort；summary 不支持不生成）
        if let Some(effort) = &self.config.reasoning_effort {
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
            .map_err(super::network_error)?;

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

        // byte stream → SSE → 每个 data 解析成 GenerationEvent（一个事件可产出多个事件）
        let mut parser = ResponseStreamState::default();
        let stream = resp.bytes_stream().eventsource().flat_map(move |result| {
            let events: Vec<Result<GenerationEvent, ProviderError>> = match result {
                Ok(event) => parser.parse(&event.data),
                Err(e) => vec![Err(super::network_error(e))],
            };
            futures::stream::iter(events)
        });

        Ok(Box::pin(stream))
    }

    /// 非流式调用（ContextManager 摘要用）：拼接 output 里所有 output_text
    async fn complete_responses(
        &self,
        system: &str,
        messages: &[ContextMessage],
    ) -> Result<String, ProviderError> {
        let selected_model = normalize_model(&self.config.model);
        let vision = self.config.vision_models.contains(&selected_model);
        let body = json!({
            "model": selected_model,
            "input": Self::convert_messages(system, messages, vision),
            "temperature": self.config.temperature.filter(|temperature| *temperature > 0.0),
            "max_output_tokens": self.config.max_tokens,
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
            .map_err(super::network_error)?;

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

/// Image 块 → Responses 的 user message（input_image，data URL 内嵌 base64）。
/// user 消息与工具结果里的图片共用（后者拆相邻 user 消息，见 convert_messages 注释）。
/// 物化失败降级为 input_text 文字提示。
fn responses_image_message(path: &str, vision: bool) -> Value {
    // 非 vision 模型发图会被 400，降级为文字占位
    if !vision {
        return json!({
            "role": "user",
            "content": [{ "type": "input_text", "text": super::no_vision_text() }],
        });
    }
    match super::read_image_data(path) {
        Ok(img) => json!({
            "role": "user",
            "content": [{
                "type": "input_image",
                "image_url": img.data_url(),
            }],
        }),
        Err(e) => json!({
            "role": "user",
            "content": [{
                "type": "input_text",
                "text": super::image_unavailable_text(path, &e),
            }],
        }),
    }
}

#[async_trait]
impl Provider for ResponsesClient {
    async fn stream_generation(
        &self,
        system: &str,
        messages: &[ContextMessage],
        tools: &[ToolDef],
    ) -> Result<GenerationEventStream, ProviderError> {
        self.stream_responses(system, messages, tools).await
    }

    async fn complete_generation(
        &self,
        system: &str,
        messages: &[ContextMessage],
    ) -> Result<String, ProviderError> {
        self.complete_responses(system, messages).await
    }
}

/// 解析一个 SSE data（Responses API 流式事件 JSON）→ GenerationEvent 列表
///
/// 处理的事件类型（deepseek 实测返回，标准 Responses 协议）：
/// - response.reasoning_text.delta / response.reasoning_summary_text.delta → Thinking
/// - response.output_text.delta → TextDelta
/// - response.output_item.added（item.type=function_call）→ ToolCallBegin（id = item.call_id）
/// - response.function_call_arguments.delta → ToolCallDelta
/// - response.output_item.done（item.type=function_call）→ ToolCallEnd
/// - response.completed → Done（usage 在 response.usage）
/// - response.failed → Err
/// - 其余（response.created / in_progress / content_part.* 等）忽略
#[derive(Default)]
struct ResponseStreamState {
    /// Responses 的 function_call 同时带 `item.id` 和 `call_id`：
    /// 参数增量使用前者，工具结果和上层事件使用后者。
    call_id_by_item: HashMap<String, String>,
}

impl ResponseStreamState {
    fn parse(&mut self, data: &str) -> Vec<Result<GenerationEvent, ProviderError>> {
        let mut events: Vec<Result<GenerationEvent, ProviderError>> = Vec::new();

        // [DONE] 尾巴：deepseek 的 Responses 流末尾会补一个（官方参考明说；OpenAI 官方没有）。
        // 它不携带信息，终端事件（completed/incomplete/failed）才是权威收尾——忽略即可
        if data.trim() == "[DONE]" {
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

        let kind = json["type"].as_str().unwrap_or("");
        match kind {
            // ── 思考链（deepseek 用 reasoning_text.delta；OpenAI 官方用 reasoning_summary_text.delta）──
            "response.reasoning_text.delta" | "response.reasoning_summary_text.delta" => {
                if let Some(delta) = json["delta"].as_str()
                    && !delta.is_empty()
                {
                    events.push(Ok(GenerationEvent::ThinkingDelta {
                        text: delta.to_string(),
                    }));
                }
            }
            // ── 正文 ──
            // 注意：正文增量在 delta 字段（OpenAI/DeepSeek Responses 协议统一如此，
            // 与 reasoning_text.delta 同构）——不能用 text，否则默认 provider 无文本输出。
            "response.output_text.delta" => {
                if let Some(delta) = json["delta"].as_str()
                    && !delta.is_empty()
                {
                    events.push(Ok(GenerationEvent::TextDelta {
                        text: delta.to_string(),
                    }));
                }
            }
            // ── 工具调用开始：output_item.added 且 item.type=function_call ──
            "response.output_item.added" => {
                events.extend(self.begin_tool_call(&json["item"]));
            }
            // ── 工具参数增量（item_id 标识归属的 function_call，并行多调用靠它分槽）──
            "response.function_call_arguments.delta" => {
                if let Some(delta) = json["delta"].as_str()
                    && !delta.is_empty()
                {
                    events.push(self.tool_call_delta(&json, delta));
                }
            }
            // ── 工具调用结束：output_item.done 且 item.type=function_call ──
            "response.output_item.done" => {
                events.extend(self.finish_tool_call(&json["item"]));
            }
            // ── 响应完成（usage 在 response.usage）──
            "response.completed" => {
                events.push(Ok(GenerationEvent::Done {
                    usage: response_usage(&json),
                }));
                self.clear_calls();
            }
            // ── 响应被截断（max_output_tokens 等）：正常结束，避免循环挂起。
            //    incomplete 同样携带完整 response 对象（deepseek 官方文档），usage 照常解析 ──
            "response.incomplete" => {
                events.push(Ok(GenerationEvent::Done {
                    usage: response_usage(&json),
                }));
                self.clear_calls();
            }
            // ── 失败 ──
            "response.failed" => {
                let message = json["response"]["error"]["message"]
                    .as_str()
                    .unwrap_or("response.failed");
                events.push(Err(super::api_error(0, message.to_string())));
                self.clear_calls();
            }
            _ => {} // 忽略创建/进行中/内容块等事件
        }

        events
    }

    fn begin_tool_call(&mut self, item: &Value) -> Option<Result<GenerationEvent, ProviderError>> {
        if item["type"].as_str() != Some("function_call") {
            return None;
        }

        let Some(item_id) = item["id"].as_str() else {
            return Some(Err(ProviderError::StreamParse(
                "output_item.added missing function_call item id".to_string(),
            )));
        };
        let Some(call_id) = item["call_id"].as_str() else {
            return Some(Err(ProviderError::StreamParse(
                "output_item.added missing function_call call_id".to_string(),
            )));
        };
        let Some(name) = item["name"].as_str() else {
            return Some(Err(ProviderError::StreamParse(
                "output_item.added missing function_call name".to_string(),
            )));
        };

        self.call_id_by_item
            .insert(item_id.to_string(), call_id.to_string());
        Some(Ok(GenerationEvent::ToolCallBegin {
            id: call_id.to_string(),
            name: name.to_string(),
        }))
    }

    fn tool_call_delta(
        &self,
        event: &Value,
        delta: &str,
    ) -> Result<GenerationEvent, ProviderError> {
        let item_id = event["item_id"].as_str().ok_or_else(|| {
            ProviderError::StreamParse("function_call_arguments.delta missing item_id".to_string())
        })?;
        let call_id = self.call_id_by_item.get(item_id).ok_or_else(|| {
            ProviderError::StreamParse(format!(
                "function_call_arguments.delta arrived before output_item.added for item {item_id}"
            ))
        })?;

        Ok(GenerationEvent::ToolCallDelta {
            id: call_id.clone(),
            args_json: delta.to_string(),
        })
    }

    fn finish_tool_call(&mut self, item: &Value) -> Option<Result<GenerationEvent, ProviderError>> {
        if item["type"].as_str() != Some("function_call") {
            return None;
        }

        let Some(item_id) = item["id"].as_str() else {
            return Some(Err(ProviderError::StreamParse(
                "output_item.done missing function_call item id".to_string(),
            )));
        };
        let mapped_call_id = self.call_id_by_item.remove(item_id);
        let Some(call_id) = item["call_id"]
            .as_str()
            .map(str::to_string)
            .or(mapped_call_id)
        else {
            return Some(Err(ProviderError::StreamParse(format!(
                "output_item.done has no call_id for item {item_id}"
            ))));
        };

        Some(Ok(GenerationEvent::ToolCallEnd { id: call_id }))
    }

    fn clear_calls(&mut self) {
        self.call_id_by_item.clear();
    }
}

fn response_usage(event: &Value) -> TokenUsage {
    let usage = &event["response"]["usage"];
    TokenUsage {
        input_tokens: usage["input_tokens"].as_u64().unwrap_or(0) as u32,
        output_tokens: usage["output_tokens"].as_u64().unwrap_or(0) as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(data: &str) -> Vec<Result<GenerationEvent, ProviderError>> {
        ResponseStreamState::default().parse(data)
    }

    #[test]
    fn convert_user_and_system() {
        let system = "sys";
        let msgs = vec![ContextMessage::user("你好")];
        let input = ResponsesClient::convert_messages(system, &msgs, false);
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
            ContextMessage {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "call_01".into(),
                    name: "get_weather".into(),
                    input: json!({ "city": "Beijing" }),
                }],
            },
            ContextMessage::tool_result("call_01", "sunny", false),
        ];
        let input = ResponsesClient::convert_messages("sys", &msgs, false);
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
        let msgs = vec![ContextMessage::tool_result("call_02", "boom", true)];
        let input = ResponsesClient::convert_messages("sys", &msgs, false);
        assert_eq!(
            input[1]["output"],
            Value::String("Error: boom".into()),
            "is_error 结果需带 Error 前缀（Responses 协议无 is_error 字段）"
        );
    }

    #[test]
    fn parse_reasoning_delta() {
        let data = r#"{"type":"response.reasoning_text.delta","delta":"思考中","item_id":"x"}"#;
        let events = parse(data);
        assert!(matches!(
            events[0],
            Ok(GenerationEvent::ThinkingDelta { .. })
        ));
    }

    #[test]
    fn parse_text_delta() {
        // 正文增量在 delta 字段（OpenAI/DeepSeek 协议），不在 text
        let data = r#"{"type":"response.output_text.delta","delta":"hello","item_id":"x"}"#;
        let events = parse(data);
        assert!(matches!(&events[0], Ok(GenerationEvent::TextDelta { text }) if text == "hello"));
    }

    #[test]
    fn parse_text_delta_ignores_wrong_field() {
        // 用 text 字段（旧错误实现）应解析不到正文
        let data = r#"{"type":"response.output_text.delta","text":"nope","item_id":"x"}"#;
        let events = parse(data);
        assert!(events.is_empty(), "错误字段不应产生 TextDelta: {events:?}");
    }

    #[test]
    fn parse_function_call_added_and_done() {
        let added = r#"{"type":"response.output_item.added","item":{"id":"fc_1","type":"function_call","call_id":"call_00_abc","name":"get_weather","arguments":""}}"#;
        let mut parser = ResponseStreamState::default();
        let events = parser.parse(added);
        assert!(
            matches!(&events[0], Ok(GenerationEvent::ToolCallBegin { id, name })
            if id.as_str() == "call_00_abc" && name.as_str() == "get_weather")
        );

        let done = r#"{"type":"response.output_item.done","item":{"id":"fc_1","type":"function_call","call_id":"call_00_abc","name":"get_weather","arguments":"{}"}}"#;
        let events = parser.parse(done);
        assert!(
            matches!(&events[0], Ok(GenerationEvent::ToolCallEnd { id }) if id.as_str() == "call_00_abc")
        );
    }

    #[test]
    fn parse_args_delta() {
        let mut parser = ResponseStreamState::default();
        parser.parse(
            r#"{"type":"response.output_item.added","item":{"id":"fc_1","type":"function_call","call_id":"call_abc","name":"get_weather","arguments":""}}"#,
        );
        let data = r#"{"type":"response.function_call_arguments.delta","delta":"{\"city\":","item_id":"fc_1"}"#;
        let events = parser.parse(data);
        assert!(
            matches!(&events[0], Ok(GenerationEvent::ToolCallDelta { id, args_json })
            if id == "call_abc" && args_json.as_str() == r#"{"city":"#)
        );
    }

    #[test]
    fn parse_completed_usage() {
        let data = r#"{"type":"response.completed","response":{"usage":{"input_tokens":100,"output_tokens":50,"total_tokens":150}}}"#;
        let events = parse(data);
        assert!(matches!(&events[0], Ok(GenerationEvent::Done { usage })
            if usage.input_tokens == 100 && usage.output_tokens == 50));
    }

    #[test]
    fn parse_incomplete_usage() {
        // incomplete（max_output_tokens 截断）同样带 usage（deepseek 官方文档）
        let data = r#"{"type":"response.incomplete","response":{"usage":{"input_tokens":80,"output_tokens":40}}}"#;
        let events = parse(data);
        assert!(matches!(&events[0], Ok(GenerationEvent::Done { usage })
            if usage.input_tokens == 80 && usage.output_tokens == 40));
    }

    #[test]
    fn parse_args_delta_routes_by_item_id() {
        // 并行多调用：arguments.delta 靠 item_id 标识归属（deepseek 恒并行场景）
        let mut parser = ResponseStreamState::default();
        parser.parse(
            r#"{"type":"response.output_item.added","item":{"id":"fc_1","type":"function_call","call_id":"call_a","name":"one","arguments":""}}"#,
        );
        parser.parse(
            r#"{"type":"response.output_item.added","item":{"id":"fc_2","type":"function_call","call_id":"call_b","name":"two","arguments":""}}"#,
        );
        let data =
            r#"{"type":"response.function_call_arguments.delta","item_id":"fc_2","delta":"{\"pa"}"#;
        let events = parser.parse(data);
        assert!(
            matches!(&events[0], Ok(GenerationEvent::ToolCallDelta { id, args_json })
            if id == "call_b" && args_json == "{\"pa")
        );
    }

    #[test]
    fn parse_function_call_done_falls_back_to_item_mapping() {
        let mut parser = ResponseStreamState::default();
        parser.parse(
            r#"{"type":"response.output_item.added","item":{"id":"fc_1","type":"function_call","call_id":"call_a","name":"one","arguments":""}}"#,
        );

        let events = parser.parse(
            r#"{"type":"response.output_item.done","item":{"id":"fc_1","type":"function_call","name":"one","arguments":"{}"}}"#,
        );
        assert!(matches!(&events[0], Ok(GenerationEvent::ToolCallEnd { id }) if id == "call_a"));
    }

    #[test]
    fn parse_args_delta_before_added_is_protocol_error() {
        let mut parser = ResponseStreamState::default();
        let events = parser.parse(
            r#"{"type":"response.function_call_arguments.delta","item_id":"fc_missing","delta":"{}"}"#,
        );
        assert!(matches!(
            events.as_slice(),
            [Err(ProviderError::StreamParse(message))]
                if message.contains("arrived before output_item.added")
        ));
    }

    #[test]
    fn terminal_response_clears_call_mappings() {
        let mut parser = ResponseStreamState::default();
        parser.parse(
            r#"{"type":"response.output_item.added","item":{"id":"fc_1","type":"function_call","call_id":"call_a","name":"one","arguments":""}}"#,
        );
        parser.parse(r#"{"type":"response.completed","response":{"usage":{}}}"#);

        let events = parser.parse(
            r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{}"}"#,
        );
        assert!(matches!(
            events.as_slice(),
            [Err(ProviderError::StreamParse(message))] if message.contains("arrived before")
        ));
    }

    #[test]
    fn convert_thinking_to_reasoning_item() {
        // 思考链 → 独立 reasoning item 明文回传（deepseek 支持，Codex 同款格式）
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
        let out = ResponsesClient::convert_messages("sys", &msgs, false);
        assert_eq!(out[1]["type"], "reasoning");
        assert_eq!(out[1]["content"][0]["type"], "reasoning_text");
        assert_eq!(out[1]["content"][0]["text"], "需要先读文件");
        assert_eq!(out[2]["type"], "function_call");
    }

    #[test]
    fn parse_failed() {
        let data = r#"{"type":"response.failed","response":{"error":{"message":"boom"}}}"#;
        let events = parse(data);
        assert!(matches!(events[0], Err(ProviderError::Api { .. })));
    }

    #[test]
    fn parse_done_marker_ignored() {
        // deepseek 的 Responses 流末尾带 data: [DONE]（OpenAI 官方没有），应静默忽略
        let events = parse("[DONE]");
        assert!(events.is_empty(), "[DONE] 应被忽略: {events:?}");
    }

    #[test]
    fn parse_ignores_meta_events() {
        for data in [
            r#"{"type":"response.created","response":{}}"#,
            r#"{"type":"response.in_progress"}"#,
            r#"{"type":"response.content_part.added"}"#,
        ] {
            let events = parse(data);
            assert!(events.is_empty(), "meta 事件应被忽略: {data}");
        }
    }
    #[test]
    fn image_message_vision_on_off() {
        let path = crate::agent::provider::test_support::write_test_png("wem_test_responses.png");
        let msgs = vec![ContextMessage {
            role: Role::User,
            content: vec![ContentBlock::Image { path: path.clone() }],
        }];
        // vision=true：input_image（data URL）
        let on = ResponsesClient::convert_messages("sys", &msgs, true);
        assert_eq!(on[1]["content"][0]["type"], "input_image");
        assert!(
            on[1]["content"][0]["image_url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        // vision=false：降级 input_text
        let off = ResponsesClient::convert_messages("sys", &msgs, false);
        assert_eq!(off[1]["content"][0]["type"], "input_text");
        assert!(
            off[1]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("no vision")
        );
    }

    #[test]
    fn tool_result_image_split_to_user_message() {
        // 工具结果图片：output 只装文字，图拆相邻 user 消息（function_call_output 塞不进图）
        let path =
            crate::agent::provider::test_support::write_test_png("wem_test_responses_tool.png");
        let msgs = vec![ContextMessage::tool_result_blocks(
            "call_1",
            vec![
                ContentBlock::Text {
                    text: "shot ok".into(),
                },
                ContentBlock::Image { path: path.clone() },
            ],
            false,
        )];
        let out = ResponsesClient::convert_messages("sys", &msgs, true);
        assert_eq!(out[1]["type"], "function_call_output");
        assert_eq!(out[1]["output"].as_str().unwrap(), "shot ok");
        assert_eq!(out[2]["content"][0]["type"], "input_image");
    }

    #[test]
    fn multi_tool_round_images_flush_after_all_outputs() {
        // 同一轮双工具结果，第一个带图：图片 user 消息必须在全部
        // function_call_output 之后（output 要紧跟对应的 function_call）
        let path = crate::agent::provider::test_support::write_test_png("wem_test_resp_multi.png");
        let msgs = vec![ContextMessage {
            role: Role::User,
            content: vec![
                ContentBlock::ToolResult {
                    tool_use_id: "call_a".into(),
                    content: vec![
                        ContentBlock::Text {
                            text: "shot".into(),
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
        let out = ResponsesClient::convert_messages("sys", &msgs, true);
        assert_eq!(out[1]["type"], "function_call_output");
        assert_eq!(out[1]["call_id"], "call_a");
        assert_eq!(out[2]["type"], "function_call_output");
        assert_eq!(out[2]["call_id"], "call_b");
        assert_eq!(out[3]["content"][0]["type"], "input_image");
    }
}
