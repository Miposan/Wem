//! AnthropicClient — Claude / 兼容 API 的流式实现
//!
//! 【整体思路】
//! 这个文件实现了 Provider trait，专门对接 Anthropic Claude API。
//!
//! 【为什么不直接用 SDK 的 streaming？】
//! 和 &body，导致生命周期无法满足 Provider::stream() 返回 'static stream 的要求。
//! 所以折中方案：用 SDK 的类型定义（反序列化 SSE 事件），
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

//! 【deepseek Anthropic 端点（官方文档，2026-08）】
//! base_url https://api.deepseek.com/anthropic（endpoint 拼接后 /anthropic/messages），
//! 模型名自动映射：claude-opus* → deepseek-v4-pro，claude-haiku/sonnet* → deepseek-v4-flash，
//! 未知模型名 → v4-flash。x-api-key 全支持；anthropic-version/beta header 忽略；
//! thinking 参数支持（budget_tokens 忽略）；thinking 块回传 Supported（Wem 因未存signature 统一剥离，见 convert_messages）；redacted_thinking 不支持；
//! tool_result.is_error / cache_control 忽略；图片与 document 输入不支持（deepseek 端点
//! 能力限制——Wem 侧投影已支持 image 块，接真 Anthropic / 声明了 vision 的端点即用）。

use async_trait::async_trait;
use eventsource_stream::Eventsource; // 把 reqwest byte stream 解析为 SSE 事件
use futures::StreamExt;              // 提供 .map() 等流操作
use reqwest::Client;                 // HTTP 客户端，手动发请求
use serde::Serialize;
use serde_json::Value;

use super::{ClientConfig, Message, Provider, ProviderError, StreamEvent, StreamResult, TokenUsage, ToolDef, normalize_model};
use wem_protocol::provider::RequestOptions;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<serde_json::Value>, // 思考强度（{"effort":"high"/"max"}，deepseek 档位）
}

// ─── AnthropicProvider ─────────────────────────────────────────
// 持有 HTTP 客户端和 API 配置，实现 Provider trait

pub struct AnthropicClient {
    client: Client,       // reqwest HTTP 客户端（可复用连接池）
    api_key: String,      // Anthropic API Key
    base_url: String,     // API 基地址，默认 https://api.anthropic.com/v1
    model: String,        // 默认模型
    max_tokens: u32,      // 默认最大输出 token
    options: RequestOptions, // 请求选项（thinking 开关/预算/思考强度）
    // vision 模型 id 集合（normalize 后）——不在集合内的模型投影时图片降级为文字（防 400）
    vision_models: std::collections::HashSet<String>,
}

impl AnthropicClient {
    /// 构造：ClientConfig（端点参数）
    pub fn new(cfg: ClientConfig) -> Self {
        let ClientConfig { api_key, base_url, model, max_tokens, headers: custom_headers, options, vision_models } = cfg;
        let client = if custom_headers.is_empty() {
            Client::new()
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
            Client::builder()
                .default_headers(headers)
                .build()
                .unwrap_or_else(|_| Client::new())
        };
        Self {
            client,
            api_key,
            base_url,
            model,
            max_tokens,
            options,
            vision_models,
        }
    }

    /// 将内部 Message 列表转换为 Anthropic API 要求的 JSON 格式
    ///
    /// 关键差异：
    /// - Anthropic 的 system prompt 不在 messages 里（放在请求体的顶层 system 字段）
    /// - Anthropic 只认 "user" / "assistant" 两种 role
    /// - content 可以是纯字符串，也可以是 content block 数组
    /// - Thinking 块剥离：thinking 回传需带原始 signature 加密签名，Wem 未存
    ///   签名（deepseek Anthropic 端点支持明文 thinking，但保持统一策略——
    ///   真 Anthropic 会拒无签名块，剥离最稳，代价是思考不延续）
    /// - 图片（含工具结果里的）：tool_result.content 原生支持 image 块，子块直投影
    fn convert_messages(messages: &[Message], vision: bool) -> Vec<serde_json::Value> {
        messages
            .iter()
            // 过滤掉 System 角色消息（system prompt 已在请求体顶层）
            .filter(|m| m.role != super::Role::System)
            .filter_map(|m| {
                let role = match m.role {
                    super::Role::User | super::Role::System => "user",
                    super::Role::Assistant => "assistant",
                };
                let blocks: Vec<serde_json::Value> = m.content.iter().filter_map(|b| match b {
                    super::ContentBlock::Thinking { .. } => None, // 剥离，见函数注释
                    super::ContentBlock::Text { text } => Some(serde_json::json!({
                        "type": "text",
                        "text": text,
                    })),
                    super::ContentBlock::ToolUse { id, name, input } => Some(serde_json::json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": input,
                    })),
                    super::ContentBlock::ToolResult { tool_use_id, content, is_error } => {
                        // 子块投影：Text 形状同构直出，Image 物化成 Anthropic image 块
                        //（executor 恒产 Text 块，subs 不会为空）
                        let subs: Vec<serde_json::Value> = content.iter().filter_map(|b| match b {
                            super::ContentBlock::Text { text } => Some(serde_json::json!({
                                "type": "text",
                                "text": text,
                            })),
                            super::ContentBlock::Image { path } => Some(anthropic_image_block(path, vision)),
                            _ => None,
                        }).collect();
                        Some(serde_json::json!({
                            "type": "tool_result",
                            "tool_use_id": tool_use_id,
                            "content": subs,
                            "is_error": is_error,
                        }))
                    }
                    super::ContentBlock::Image { path } => Some(anthropic_image_block(path, vision)),
                }).collect();
                if blocks.is_empty() {
                    // 剥离后空消息（纯思考轮）：整条跳过——空 content 会被 Anthropic 400
                    return None;
                }
                // 单 text 块简化为纯字符串（Anthropic 两种形态等价，字符串更省字节）
                let content = if blocks.len() == 1
                    && blocks[0]["type"].as_str() == Some("text") {
                    blocks[0]["text"].clone()
                } else {
                    serde_json::Value::Array(blocks)
                };
                Some(serde_json::json!({ "role": role, "content": content }))
            })
            .collect()
    }
}

/// Image 块 → Anthropic image 块（base64 source）；物化失败降级 text 块。
/// user 消息和 tool_result.content 里通用（两处 wire 形状相同）。
fn anthropic_image_block(path: &str, vision: bool) -> serde_json::Value {
    // 非 vision 模型发图会被 400，降级为 text 块占位
    if !vision {
        return serde_json::json!({
            "type": "text",
            "text": super::no_vision_text(),
        });
    }
    match super::read_image_data(path) {
        Ok(img) => serde_json::json!({
            "type": "image",
            "source": { "type": "base64", "media_type": img.mime, "data": img.base64 },
        }),
        Err(e) => serde_json::json!({
            "type": "text",
            "text": super::image_unavailable_text(path, &e),
        }),
    }
}

#[async_trait]
impl Provider for AnthropicClient {
    async fn stream(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
    ) -> Result<StreamResult, ProviderError> {
        // 如果调用方指定了 model 且非空，用它；否则用实例默认模型
        let selected_model = normalize_model(
            model.filter(|m| !m.trim().is_empty()).unwrap_or(&self.model),
        );
        let vision = self.vision_models.contains(&selected_model);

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
            messages: Self::convert_messages(messages, vision),
            tools: sdk_tools,
            temperature: (self.options.temperature.unwrap_or(temperature) != 0.0)
                .then(|| self.options.temperature.unwrap_or(temperature)),
            stream: true, // 流式模式
            // 扩展思考：开关未显式关闭就开（Some(false) 才关）；预算可配，默认 4096
            thinking: (self.options.thinking_enabled != Some(false)).then(|| {
                let budget = self.options.thinking_budget.unwrap_or(4096);
                serde_json::json!({ "type": "enabled", "budget_tokens": budget })
            }),
            output_config: self.options.reasoning_effort.as_ref().map(|e| serde_json::json!({ "effort": e })),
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
                let retry_ms = body_text.contains("rate_limit").then_some(5000u64);
                return Err(ProviderError::RateLimited { retry_after_ms: retry_ms });
            }
            return Err(ProviderError::Api {
                status: status_code,
                message: body_text,
            });
        }

        // ── 流式处理管道 ──
        // byte stream → SSE → 手动 JSON 解析 → StreamEvent（与 responses_client / chat_client 同风格）。
        // 解析器跨事件有状态（content block index → tool_use id 映射），用 Mutex 持有
        let parser = std::sync::Mutex::new(AnthropicStreamParser::new());
        let stream = resp
            .bytes_stream()
            .eventsource()
            .flat_map(move |result| {
                let events: Vec<Result<StreamEvent, ProviderError>> = match result {
                    Ok(event) => match parser.lock() {
                        Ok(mut p) => p.parse_event(&event.data),
                        Err(_) => vec![Err(ProviderError::StreamParse("parser poisoned".into()))],
                    },
                    Err(e) => vec![Err(ProviderError::StreamParse(e.to_string()))],
                };
                futures::stream::iter(events)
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
        let selected_model = normalize_model(
            model.filter(|m| !m.trim().is_empty()).unwrap_or(&self.model),
        );
        let vision = self.vision_models.contains(&selected_model);

        let body = MessagesRequest {
            model: selected_model.to_string(),
            max_tokens: self.max_tokens,
            system: system.to_string(),
            messages: Self::convert_messages(messages, vision),
            tools: vec![],
            temperature: (self.options.temperature.unwrap_or(temperature) != 0.0)
                .then(|| self.options.temperature.unwrap_or(temperature)),
            stream: false,
            thinking: None, // 非流式（摘要用）不开 thinking
            output_config: None,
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

/// Anthropic 流式解析器（跨事件有状态）
///
/// 状态的由来：Anthropic 按顶层 index 标识 content block，content_block_start
/// （tool_use）带 id + name，后续 input_json_delta 只带 index——并行多个
/// tool_use 块时（Claude 单条消息可含多个工具调用），必须记住 index→id 映射，
/// Delta 事件才能带上正确 id（AgentLoop 按 id 分槽拼参数）。
///
/// 关键事件：
/// - content_block_start（tool_use）→ ToolCallBegin
/// - content_block_delta（text_delta / input_json_delta / thinking_delta）→ TextDelta / ToolCallDelta / Thinking
/// - content_block_stop → ToolCallEnd
/// - message_delta（usage）→ Done
/// - message_stop / [DONE] → Done
/// - error → Err
struct AnthropicStreamParser {
    /// content block index → tool_use id（content_block_start 学到）
    tool_ids: std::collections::HashMap<u32, String>,
}

impl AnthropicStreamParser {
    fn new() -> Self {
        Self { tool_ids: std::collections::HashMap::new() }
    }

    /// 解析一个 SSE data（Anthropic Messages 事件 JSON 或 "[DONE]"）→ StreamEvent 列表
    fn parse_event(&mut self, data: &str) -> Vec<Result<StreamEvent, ProviderError>> {
        let mut events = Vec::new();
        if data.trim() == "[DONE]" {
            events.push(Ok(StreamEvent::Done {
                usage: TokenUsage { input_tokens: 0, output_tokens: 0 },
            }));
            return events;
        }
        let json: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return events, // 非 JSON 的 SSE data 忽略
        };
        let index = json["index"].as_u64().unwrap_or(0) as u32;
        let kind = json["type"].as_str().unwrap_or("");
        match kind {
            "content_block_start" => {
                if json["content_block"]["type"].as_str() == Some("tool_use")
                    && let (Some(id), Some(name)) = (
                        json["content_block"]["id"].as_str(),
                        json["content_block"]["name"].as_str(),
                    ) {
                    self.tool_ids.insert(index, id.to_string());
                    events.push(Ok(StreamEvent::ToolCallBegin {
                        id: id.to_string(),
                        name: name.to_string(),
                    }));
                }
            }
            "content_block_delta" => {
                let delta = &json["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        if let Some(text) = delta["text"].as_str() {
                            events.push(Ok(StreamEvent::TextDelta { text: text.to_string() }));
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta["partial_json"].as_str() {
                            events.push(Ok(StreamEvent::ToolCallDelta {
                                id: self.tool_ids.get(&index).cloned().unwrap_or_default(),
                                args_json: partial.to_string(),
                            }));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta["thinking"].as_str() {
                            events.push(Ok(StreamEvent::Thinking { text: thinking.to_string() }));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let id = self.tool_ids.get(&index).cloned().unwrap_or_default();
                events.push(Ok(StreamEvent::ToolCallEnd { id }));
            }
            "message_delta" => {
                let output = json["usage"]["output_tokens"].as_u64().unwrap_or(0) as u32;
                events.push(Ok(StreamEvent::Done {
                    usage: TokenUsage { input_tokens: 0, output_tokens: output },
                }));
            }
            "message_stop" => {
                events.push(Ok(StreamEvent::Done {
                    usage: TokenUsage { input_tokens: 0, output_tokens: 0 },
                }));
            }
            "error" => {
                let msg = json["error"]["message"]
                    .as_str()
                        .unwrap_or("Anthropic stream error");
                    events.push(Err(ProviderError::Api { status: 500, message: msg.to_string() }));
                }
                _ => {} // message_start / ping 等忽略
            }
            events
        }
    }

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::message::{ContentBlock, Role};

    #[test]
    fn image_block_vision_on_off() {
        let path = crate::agent::provider::test_support::write_test_png("wem_test_anthropic.png");
        let msgs = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Image { path: path.clone() }],
        }];
        // vision=true：image 块（base64 source，media_type 按扩展名推断）
        let on = AnthropicClient::convert_messages(&msgs, true);
        assert_eq!(on[0]["content"][0]["type"], "image");
        assert_eq!(on[0]["content"][0]["source"]["media_type"], "image/png");
        assert!(!on[0]["content"][0]["source"]["data"].as_str().unwrap().is_empty());
        // vision=false：降级 text 块 → 单 text 块简化为字符串
        let off = AnthropicClient::convert_messages(&msgs, false);
        assert!(off[0]["content"].as_str().unwrap().contains("no vision"));
    }

    #[test]
    fn tool_result_sub_blocks_stay_in_same_message() {
        // 工具结果子块：Text 直通 + Image 物化，全部留在同一条 user 消息的
        // tool_result.content 数组里（Anthropic 原生支持，无需拆消息）
        let path = crate::agent::provider::test_support::write_test_png("wem_test_anthropic_tool.png");
        let msgs = vec![Message::tool_result_blocks(
            "t1",
            vec![
                ContentBlock::Text { text: "shot ok".into() },
                ContentBlock::Image { path: path.clone() },
            ],
            false,
        )];
        let out = AnthropicClient::convert_messages(&msgs, true);
        let tr = &out[0]["content"][0];
        assert_eq!(tr["type"], "tool_result");
        assert_eq!(tr["tool_use_id"], "t1");
        assert_eq!(tr["content"][0]["type"], "text");
        assert_eq!(tr["content"][1]["type"], "image");
    }
}
