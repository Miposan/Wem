//! AnthropicClient — Claude / 兼容 API 的流式实现
//!
//! 【整体思路】
//! 这个文件实现了 Provider trait，专门对接 Anthropic Claude API。
//!
//! 【为什么不直接用 SDK 的 streaming？】
//! SDK 的流式接口借用 &self 和 &body，生命周期无法满足 Provider::stream_generation()
//! 返回 'static stream 的要求。所以手动实现：HTTP 层用 reqwest +
//! eventsource-stream 自己管理，SSE 事件 JSON 用 serde_json::Value 解析。
//!
//! 【数据流】
//! ```text
//! Provider::stream_generation()
//!   │
//!   ├─ 1. 把内部 Message 转成 Anthropic JSON 格式
//!   ├─ 2. reqwest POST → Anthropic API
//!   ├─ 3. byte stream → SSE 事件流 (eventsource_stream)
//!   ├─ 4. SSE JSON → SDK GenerationEvent (serde 反序列化)
//!   └─ 5. SDK GenerationEvent → 我们的 GenerationEvent (统一输出)
//! ```

//! 【deepseek Anthropic 端点（官方文档，2026-08）】
//! base_url https://api.deepseek.com/anthropic（endpoint 拼接后 /anthropic/messages），
//! 模型名自动映射：claude-opus* → deepseek-v4-pro，claude-haiku/sonnet* → deepseek-v4-flash，
//! 未知模型名 → v4-flash。x-api-key 全支持；anthropic-version/beta header 忽略；
//! thinking 参数支持（budget_tokens 忽略）；thinking 块回传——签名随 signature_delta
//! 捕获、原样落盘与回传；无签名的块默认转成普通文本（内容不丢、避开真 Anthropic 的
//! 拒收），端点在配置里标了 allow_empty_signature 的按空签名形态保留（对齐 Pi）；
//! redacted_thinking 不支持；
//! tool_result.is_error / cache_control 忽略；图片与 document 输入不支持（deepseek 端点
//! 能力限制——Wem 侧投影已支持 image 块，接真 Anthropic / 声明了 vision 的端点即用）。

use async_trait::async_trait;
use eventsource_stream::Eventsource; // 把 reqwest byte stream 解析为 SSE 事件
use futures::StreamExt; // 提供 .map() 等流操作
use reqwest::Client; // HTTP 客户端，手动发请求
use serde::Serialize;
use serde_json::Value;

use super::{
    ContextMessage, GenerationEvent, GenerationEventStream, Provider, ProviderConfig, ProviderError,
    TokenUsage, ToolDef, normalize_model,
};
use wem_protocol::provider::GenerationOptions;

// ─── Anthropic API 请求结构 ───────────────────────────────────────
// 对应 POST /v1/messages 的请求体
// 文档: https://docs.anthropic.com/en/api/messages

#[derive(Debug, Serialize)]
struct MessagesRequest {
    model: String,   // 模型名，如 "claude-sonnet-4-20250514"
    max_tokens: u32, // 最大输出 token 数
    // System Prompt（顶层字段，不在 messages 里）。字符串或 block 数组两种形态：
    // 数组形态用于挂缓存断点（cache_control 只能加在块上）
    system: serde_json::Value,
    messages: Vec<serde_json::Value>, // 对话历史
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<serde_json::Value>, // 可调用的工具列表
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>, // 0.0 ~ 1.0，None 则用 API 默认值
    stream: bool,                     // true = SSE 流式返回，false = 一次性返回
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<serde_json::Value>, // 扩展思考（{"type":"enabled","budget_tokens":N}）
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<serde_json::Value>, // 思考强度（{"effort":"high"/"max"}，deepseek 档位）
}

// ─── AnthropicProvider ─────────────────────────────────────────
// 持有 HTTP 客户端和 API 配置，实现 Provider trait

pub struct AnthropicClient {
    client: Client,          // reqwest HTTP 客户端（可复用连接池）
    api_key: String,         // Anthropic API Key
    base_url: String,        // API 基地址，默认 https://api.anthropic.com/v1
    default_model: String,   // 默认模型
    max_tokens: u32,         // 默认最大输出 token
    generation: GenerationOptions, // 生成选项（思考开关、预算和强度）
    // vision 模型 id 集合（normalize 后）——不在集合内的模型投影时图片降级为文字（防 400）
    vision_models: std::collections::HashSet<String>,
    // 思考回传用空签名形态（端点配置；见 convert_messages 的回传规则）
    allow_empty_signature: bool,
}

impl AnthropicClient {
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
            allow_empty_signature,
        } = cfg;
        let client = if http_headers.is_empty() {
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
            client,
            api_key,
            base_url,
            default_model,
            max_tokens,
            generation,
            vision_models,
            allow_empty_signature,
        }
    }

    /// 消息端点候选（anthropic 兼容端点两种 base_url 形态）：
    /// - 带 /v1（官方形态 https://api.anthropic.com/v1）→ {base}/messages
    /// - 不带 /v1（deepseek/智谱兼容形态 https://.../anthropic）→
    ///   先 {base}/messages（deepseek 认），404 壳再 {base}/v1/messages（智谱认）
    fn messages_endpoints(base_url: &str) -> Vec<String> {
        let base = base_url.trim_end_matches('/');
        if base.ends_with("/v1") {
            vec![format!("{base}/messages")]
        } else {
            vec![format!("{base}/messages"), format!("{base}/v1/messages")]
        }
    }

    /// 发送消息请求（带端点候选；成功端点由调用方按响应特征判定后决定是否
    /// 换下一个候选——stream 看 content-type，complete 看 body 404 壳）
    async fn post_messages(
        &self,
        url: &str,
        body: &MessagesRequest,
    ) -> Result<reqwest::Response, ProviderError> {
        self.client
            .post(url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .json(body)
            .send()
            .await
            .map_err(|e| ProviderError::Network(e.to_string()))
    }

    /// 发送消息请求并读取完整响应体（非流式用）。非 2xx 报错；
    /// 2xx 返回 body 文本（调用方判断 404 壳后决定是否换端点）
    async fn send_and_read(
        &self,
        url: &str,
        body: &MessagesRequest,
    ) -> Result<String, ProviderError> {
        let resp = self.post_messages(url, body).await?;
        let status = resp.status();
        if !status.is_success() {
            let retry_after = super::response_retry_after(&resp);
            let body_text = resp.text().await.unwrap_or_default();
            return Err(stream_error(
                status.as_u16(),
                retry_after.as_deref(),
                body_text,
            ));
        }
        resp.text()
            .await
            .map_err(|e| ProviderError::Network(e.to_string()))
    }

    /// 将内部 Message 列表转换为 Anthropic API 要求的 JSON 格式
    ///
    /// 关键差异：
    /// - Anthropic 的 system prompt 不在 messages 里（放在请求体的顶层 system 字段）
    /// - Anthropic 只认 "user" / "assistant" 两种 role
    /// - content 可以是纯字符串，也可以是 content block 数组
    /// - Thinking 块回传规则（对齐 Pi anthropic-messages 的 convertMessages）：
    ///   带签名的原样带回；没有签名的转成普通文本块——内容不丢，也避开真
    ///   Anthropic 对无签名 thinking 块的拒收；端点在配置里标了
    ///   allow_empty_signature（兼容端点接受空签名）时，按 signature:"" 形态保留。
    ///   replay_thinking=false 时全部不传（摘要等短途请求不需要思考延续）
    /// - 图片（含工具结果里的）：tool_result.content 原生支持 image 块，子块直投影
    fn convert_messages(
        messages: &[ContextMessage],
        vision: bool,
        replay_thinking: bool,
        allow_empty_signature: bool,
    ) -> Vec<serde_json::Value> {
        messages
            .iter()
            // 过滤掉 System 角色消息（system prompt 已在请求体顶层）
            .filter(|m| m.role != super::Role::System)
            .filter_map(|m| {
                let role = match m.role {
                    super::Role::User | super::Role::System => "user",
                    super::Role::Assistant => "assistant",
                };
                let blocks: Vec<serde_json::Value> = m
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        super::ContentBlock::Thinking { text, signature } => {
                            if !replay_thinking || (text.trim().is_empty() && signature.is_none()) {
                                // 不回传（短途请求），或空思考且无签名：跳过
                                None
                            } else if let Some(sig) = signature {
                                // 带签名：原样带回（签名是端点的加密凭证，一个字不能改）
                                Some(serde_json::json!({
                                    "type": "thinking",
                                    "thinking": text,
                                    "signature": sig,
                                }))
                            } else if allow_empty_signature {
                                // 兼容端点（配置里标了标志）：接受空签名，按 thinking 形态保留
                                Some(serde_json::json!({
                                    "type": "thinking",
                                    "thinking": text,
                                    "signature": "",
                                }))
                            } else {
                                // 默认：转成普通文本块——内容不丢，也不触发真 Anthropic 的拒收
                                Some(serde_json::json!({ "type": "text", "text": text }))
                            }
                        }
                        super::ContentBlock::Text { text } => Some(serde_json::json!({
                            "type": "text",
                            "text": text,
                        })),
                        super::ContentBlock::ToolUse { id, name, input } => {
                            Some(serde_json::json!({
                                "type": "tool_use",
                                "id": id,
                                "name": name,
                                "input": input,
                            }))
                        }
                        super::ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } => {
                            // 子块投影：Text 形状同构直出，Image 物化成 Anthropic image 块
                            //（executor 恒产 Text 块，subs 不会为空）
                            let subs: Vec<serde_json::Value> = content
                                .iter()
                                .filter_map(|b| match b {
                                    super::ContentBlock::Text { text } => Some(serde_json::json!({
                                        "type": "text",
                                        "text": text,
                                    })),
                                    super::ContentBlock::Image { path } => {
                                        Some(anthropic_image_block(path, vision))
                                    }
                                    _ => None,
                                })
                                .collect();
                            Some(serde_json::json!({
                                "type": "tool_result",
                                "tool_use_id": tool_use_id,
                                "content": subs,
                                "is_error": is_error,
                            }))
                        }
                        super::ContentBlock::Image { path } => {
                            Some(anthropic_image_block(path, vision))
                        }
                    })
                    .collect();
                if blocks.is_empty() {
                    // 剥离后空消息（纯思考轮）：整条跳过——空 content 会被 Anthropic 400
                    return None;
                }
                // 单 text 块简化为纯字符串（Anthropic 两种形态等价，字符串更省字节）
                let content = if blocks.len() == 1 && blocks[0]["type"].as_str() == Some("text") {
                    blocks[0]["text"].clone()
                } else {
                    serde_json::Value::Array(blocks)
                };
                Some(serde_json::json!({ "role": role, "content": content }))
            })
            .collect()
    }

    /// 组装 /v1/messages 请求体（流式）。cache 为 true 时打三段缓存断点：
    /// system 尾、tools 尾、最后一条消息的最后一个块——断点让服务端缓存
    /// 「最长公共前缀」，身份段不再带时间戳（前缀稳定）后，重复部分
    /// 不再全价重算。兼容端点拒绝 cache_control 时调用方用 cache: false 重发。
    /// replay_thinking 控制思考块回传（见 convert_messages 注释），被端点拒收时
    /// 调用方用 replay_thinking: false 重发。
    // 参数多是请求体字段天然多，拆结构体只挪位置不降复杂度
    #[allow(clippy::too_many_arguments)]
    fn build_body(
        &self,
        model: &str,
        system: &str,
        messages: &[ContextMessage],
        vision: bool,
        sdk_tools: &[serde_json::Value],
        temperature: f32,
        options: &GenerationOptions,
        cache: bool,
        replay_thinking: bool,
    ) -> MessagesRequest {
        // system：断点版本用 block 数组形态（cache_control 只能挂块上）
        let system_value = if cache {
            serde_json::json!([{
                "type": "text",
                "text": system,
                "cache_control": { "type": "ephemeral" },
            }])
        } else {
            serde_json::Value::String(system.to_string())
        };

        // tools：末元素打断点（断点一覆盖 system + 全部工具定义）
        let mut tools_value = sdk_tools.to_vec();
        if cache && let Some(last) = tools_value.last_mut() {
            last["cache_control"] = serde_json::json!({ "type": "ephemeral" });
        }

        // messages：最后一条的最后一个块打断点（断点二覆盖到目前为止的全部历史）
        let mut messages_value = Self::convert_messages(
            messages,
            vision,
            replay_thinking,
            self.allow_empty_signature,
        );
        if cache {
            mark_last_block_cache_breakpoint(&mut messages_value);
        }

        MessagesRequest {
            model: model.to_string(),
            max_tokens: self.max_tokens,
            system: system_value,
            messages: messages_value,
            tools: tools_value,
            temperature: (options.temperature.unwrap_or(temperature) != 0.0)
                .then(|| options.temperature.unwrap_or(temperature)),
            stream: true,
            // 扩展思考：开关未显式关闭就开（Some(false) 才关）；预算可配，默认 4096
            thinking: (options.thinking_enabled != Some(false)).then(|| {
                let budget = options.thinking_budget.unwrap_or(4096);
                serde_json::json!({ "type": "enabled", "budget_tokens": budget })
            }),
            output_config: options
                .reasoning_effort
                .as_ref()
                .map(|e| serde_json::json!({ "effort": e })),
        }
    }
}

/// 非 2xx 响应的统一映射：429 特殊处理（携带建议重试间隔），其余走 api_error。
/// 流式与非流式路径共用（非流式的 404 壳判断在各自调用点先做）。
fn stream_error(status: u16, retry_after: Option<&str>, body_text: String) -> ProviderError {
    if status == 429 {
        super::rate_limit_error(retry_after)
    } else {
        super::api_error(status, body_text)
    }
}

/// 给最后一条消息的最后一个 content block 打缓存断点。
/// content 有两种形态：单文本块的简化字符串、或 block 数组——两种都覆盖：
/// 字符串形态就地转成带断点的数组形态（两种形态等价）。
fn mark_last_block_cache_breakpoint(messages: &mut [serde_json::Value]) {
    let Some(last) = messages.last_mut() else {
        return;
    };
    let Some(content) = last.get_mut("content") else {
        return;
    };
    match content {
        serde_json::Value::String(text) => {
            *content = serde_json::json!([{
                "type": "text",
                "text": text,
                "cache_control": { "type": "ephemeral" },
            }]);
        }
        serde_json::Value::Array(blocks) => {
            if let Some(serde_json::Value::Object(obj)) = blocks.last_mut() {
                obj.insert(
                    "cache_control".into(),
                    serde_json::json!({ "type": "ephemeral" }),
                );
            }
        }
        _ => {}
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
    async fn stream_generation(
        &self,
        system: &str,
        messages: &[ContextMessage],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&GenerationOptions>,
    ) -> Result<GenerationEventStream, ProviderError> {
        // 如果调用方指定了 model 且非空，用它；否则用实例默认模型
        let selected_model = normalize_model(
            model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(&self.default_model),
        );
        let vision = self.vision_models.contains(&selected_model);
        // 会话级覆盖合流（三级配置：会话 > provider > 全局）
        let options = self.generation.effective(overrides);

        // 把内部 ToolDef 转为 Anthropic 工具 JSON 格式
        let sdk_tools: Vec<serde_json::Value> = tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.input_schema,
                })
            })
            .collect();

        // 请求体默认打缓存断点（system 尾 / tools 尾 / 最后一条消息）且回传思考（见 build_body）
        let body = self.build_body(
            &selected_model,
            system,
            messages,
            vision,
            &sdk_tools,
            temperature,
            &options,
            true,
            true,
        );

        // ── 发送 HTTP 请求（anthropic 兼容端点候选：不带 /v1 时先试
        // {base}/messages，返回 404 壳（智谱）再切 {base}/v1/messages）──
        let endpoints = Self::messages_endpoints(&self.base_url);
        // 记住实际生效的候选端点：降级重发要发给它，不能打回壳端点
        let mut endpoint_idx = 0usize;
        let mut resp = self.post_messages(&endpoints[0], &body).await?;
        if endpoints.len() > 1 && looks_like_404_shell_response(&resp) {
            // 第一个端点返回的是 404 壳（HTTP 200 但 body 是错误 JSON，
            // 非 SSE 流）——切下一个候选（带 /v1 的端点）
            endpoint_idx = 1;
            resp = self.post_messages(&endpoints[endpoint_idx], &body).await?;
        }

        // ── 处理非 2xx ──
        // 兼容端点若因严格 schema 拒绝 cache_control（400 且报错提到该字段），
        // 去断点重发一次——缓存是优化不是依赖，不接受优化时退回无缓存请求
        if !resp.status().is_success() {
            let status_code = resp.status().as_u16();
            let retry_after = super::response_retry_after(&resp);
            let body_text = resp.text().await.unwrap_or_default();
            if status_code == 400 && body_text.contains("cache_control") {
                let plain = self.build_body(
                    &selected_model,
                    system,
                    messages,
                    vision,
                    &sdk_tools,
                    temperature,
                    &options,
                    false,
                    true,
                );
                resp = self.post_messages(&endpoints[endpoint_idx], &plain).await?;
            } else {
                return Err(stream_error(status_code, retry_after.as_deref(), body_text));
            }
        }
        if !resp.status().is_success() {
            let status_code = resp.status().as_u16();
            let retry_after = super::response_retry_after(&resp);
            let body_text = resp.text().await.unwrap_or_default();
            return Err(stream_error(status_code, retry_after.as_deref(), body_text));
        }

        // ── 流式处理管道 ──
        // byte stream → SSE → 手动 JSON 解析 → GenerationEvent（与 responses_client / chat_client 同风格）。
        // 解析器跨事件有状态（content block index → tool_use id 映射），用 Mutex 持有
        let parser = std::sync::Mutex::new(AnthropicStreamParser::new());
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

    /// 非流式调用 — 一次性返回完整文本
    /// 主要供 ContextManager 做上下文压缩/摘要时使用
    async fn complete_generation(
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
                .unwrap_or(&self.default_model),
        );
        let vision = self.vision_models.contains(&selected_model);
        let options = self.generation.effective(overrides);

        // 摘要是一次性调用，不打缓存断点（无重复前缀可缓存）
        let body = MessagesRequest {
            model: selected_model.to_string(),
            max_tokens: self.max_tokens,
            system: serde_json::Value::String(system.to_string()),
            messages: Self::convert_messages(messages, vision, false, self.allow_empty_signature),
            tools: vec![],
            temperature: (options.temperature.unwrap_or(temperature) != 0.0)
                .then(|| options.temperature.unwrap_or(temperature)),
            stream: false,
            thinking: None, // 非流式（摘要用）不开 thinking
            output_config: None,
        };

        // ── 发送 HTTP 请求（anthropic 兼容端点候选）──
        // 非流式成功响应也是 application/json，不能像 stream 那样看 content-type
        // 判断 404 壳；只能读 body：{"code":500,"msg":"404 NOT_FOUND"} 即壳
        let endpoints = Self::messages_endpoints(&self.base_url);
        let mut body_text = self.send_and_read(&endpoints[0], &body).await?;
        if endpoints.len() > 1 && is_404_shell_body(&body_text) {
            body_text = self.send_and_read(&endpoints[1], &body).await?;
        }
        let json: serde_json::Value = serde_json::from_str(&body_text)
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

/// 判断响应是否为「404 壳」：部分 anthropic 兼容端点（智谱）把路由 404 包在
/// HTTP 200 响应体里（{"code":500,"msg":"404 NOT_FOUND"}），content-type 是
/// application/json 而非正常的 text/event-stream。正常流式响应不会被误判
/// （SSE content-type 不含 json）。判断只看 header 不读 body——读了会消费流。
fn looks_like_404_shell_response(resp: &reqwest::Response) -> bool {
    if !resp.status().is_success() {
        return false;
    }
    resp.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| ct.contains("application/json"))
        .unwrap_or(false)
}

/// 判断 body 是否为 404 壳（非流式响应用，需读 body）：
/// 智谱把路由 404 包成 {"code":500,"msg":"404 NOT_FOUND","success":false}。
/// 正常响应（有 content 数组）不会被误判。
fn is_404_shell_body(body: &str) -> bool {
    let t = body.trim_start();
    t.starts_with('{')
        && (t.contains("\"404\"") || t.contains("NOT_FOUND") || t.contains("404 NOT_FOUND"))
        && !t.contains("\"content\"")
}

/// Anthropic 流式解析器（跨事件有状态）
///
/// 状态的由来：Anthropic 按顶层 index 标识 content block，content_block_start
/// （tool_use）带 id + name，后续 input_json_delta 只带 index——并行多个
/// tool_use 块时（Claude 单条消息可含多个工具调用），必须记住 index→id 映射，
/// Delta 事件才能带上正确 id（AgentLoop 按 id 分槽拼参数）。
///
/// 关键事件：
/// - content_block_start（tool_use）→ ToolCallBegin；（thinking 且自带 signature）→ ThinkingSignature
/// - content_block_delta（text_delta / input_json_delta / thinking_delta / signature_delta）→ TextDelta / ToolCallDelta / ThinkingDelta / ThinkingSignature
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
        Self {
            tool_ids: std::collections::HashMap::new(),
        }
    }

    /// 解析一个 SSE data（Anthropic Messages 事件 JSON 或 "[DONE]"）→ GenerationEvent 列表
    fn parse_event(&mut self, data: &str) -> Vec<Result<GenerationEvent, ProviderError>> {
        let mut events = Vec::new();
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
                    )
                {
                    self.tool_ids.insert(index, id.to_string());
                    events.push(Ok(GenerationEvent::ToolCallBegin {
                        id: id.to_string(),
                        name: name.to_string(),
                    }));
                } else if json["content_block"]["type"].as_str() == Some("thinking")
                    && let Some(sig) = json["content_block"]["signature"].as_str()
                    && !sig.is_empty()
                {
                    // 个别端点把签名放在块开头（标准位置是后面的 signature_delta）
                    events.push(Ok(GenerationEvent::ThinkingSignature {
                        signature: sig.to_string(),
                    }));
                }
            }
            "content_block_delta" => {
                let delta = &json["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        if let Some(text) = delta["text"].as_str() {
                            events.push(Ok(GenerationEvent::TextDelta {
                                text: text.to_string(),
                            }));
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta["partial_json"].as_str() {
                            events.push(Ok(GenerationEvent::ToolCallDelta {
                                id: self.tool_ids.get(&index).cloned().unwrap_or_default(),
                                args_json: partial.to_string(),
                            }));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta["thinking"].as_str() {
                            events.push(Ok(GenerationEvent::ThinkingDelta {
                                text: thinking.to_string(),
                            }));
                        }
                    }
                    Some("signature_delta") => {
                        // 思考块的签名：标准在这里单独送一次，捕获后原样回传
                        if let Some(sig) = delta["signature"].as_str()
                            && !sig.is_empty()
                        {
                            events.push(Ok(GenerationEvent::ThinkingSignature {
                                signature: sig.to_string(),
                            }));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let id = self.tool_ids.get(&index).cloned().unwrap_or_default();
                events.push(Ok(GenerationEvent::ToolCallEnd { id }));
            }
            "message_delta" => {
                let output = json["usage"]["output_tokens"].as_u64().unwrap_or(0) as u32;
                events.push(Ok(GenerationEvent::Done {
                    usage: TokenUsage {
                        input_tokens: 0,
                        output_tokens: output,
                    },
                }));
            }
            "message_stop" => {
                events.push(Ok(GenerationEvent::Done {
                    usage: TokenUsage {
                        input_tokens: 0,
                        output_tokens: 0,
                    },
                }));
            }
            "error" => {
                let msg = json["error"]["message"]
                    .as_str()
                    .unwrap_or("Anthropic stream error");
                events.push(Err(super::api_error(500, msg.to_string())));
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
        let msgs = vec![ContextMessage {
            role: Role::User,
            content: vec![ContentBlock::Image { path: path.clone() }],
        }];
        // vision=true：image 块（base64 source，media_type 按扩展名推断）
        let on = AnthropicClient::convert_messages(&msgs, true, true, false);
        assert_eq!(on[0]["content"][0]["type"], "image");
        assert_eq!(on[0]["content"][0]["source"]["media_type"], "image/png");
        assert!(
            !on[0]["content"][0]["source"]["data"]
                .as_str()
                .unwrap()
                .is_empty()
        );
        // vision=false：降级 text 块 → 单 text 块简化为字符串
        let off = AnthropicClient::convert_messages(&msgs, false, true, false);
        assert!(off[0]["content"].as_str().unwrap().contains("no vision"));
    }

    #[test]
    fn tool_result_sub_blocks_stay_in_same_message() {
        // 工具结果子块：Text 直通 + Image 物化，全部留在同一条 user 消息的
        // tool_result.content 数组里（Anthropic 原生支持，无需拆消息）
        let path =
            crate::agent::provider::test_support::write_test_png("wem_test_anthropic_tool.png");
        let msgs = vec![ContextMessage {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: vec![
                    ContentBlock::Text {
                        text: "shot ok".into(),
                    },
                    ContentBlock::Image { path: path.clone() },
                ],
                is_error: false,
            }],
        }];
        let out = AnthropicClient::convert_messages(&msgs, true, true, false);
        let tr = &out[0]["content"][0];
        assert_eq!(tr["type"], "tool_result");
        assert_eq!(tr["tool_use_id"], "t1");
        assert_eq!(tr["content"][0]["type"], "text");
        assert_eq!(tr["content"][1]["type"], "image");
    }

    /// 思考签名：标准位置是 signature_delta；个别端点把签名放在块开头，同样捕获
    #[test]
    fn parse_thinking_signature_from_delta_and_block_start() {
        let mut p = AnthropicStreamParser::new();
        let delta = p.parse_event(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-xyz"}}"#,
        );
        assert!(
            matches!(&delta[0], Ok(GenerationEvent::ThinkingSignature { signature }) if signature == "sig-xyz"),
            "{delta:?}"
        );

        let start = p.parse_event(
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":"sig-abc"}}"#,
        );
        assert!(
            matches!(&start[0], Ok(GenerationEvent::ThinkingSignature { signature }) if signature == "sig-abc"),
            "{start:?}"
        );
    }

    /// 思考回传（对齐 Pi 的三种形态）：带签名原样带回；无签名默认转普通文本
    /// （内容不丢、避开真 Anthropic 的拒收）；标了 allow_empty_signature 的端点
    /// 按空签名形态保留；replay_thinking=false（摘要）全不传；空思考且无签名跳过
    #[test]
    fn thinking_replay_signed_verbatim_unsigned_to_text_or_empty_signature() {
        let msgs = vec![ContextMessage {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    text: "先看看文件".into(),
                    signature: Some("sig-1".into()),
                },
                ContentBlock::Thinking {
                    text: "没签名的思考".into(),
                    signature: None,
                },
                ContentBlock::Thinking {
                    text: String::new(),
                    signature: None,
                },
                ContentBlock::Text { text: "ok".into() },
            ],
        }];

        // 默认（未标记）：签名块原样、无签名块转文本、空思考块跳过
        let out = AnthropicClient::convert_messages(&msgs, false, true, false);
        let blocks = out[0]["content"].as_array().expect("多块内容为数组形态");
        assert_eq!(blocks.len(), 3, "空思考无签名的块应跳过: {blocks:?}");
        assert_eq!(blocks[0]["type"], "thinking");
        assert_eq!(blocks[0]["signature"], "sig-1");
        assert_eq!(blocks[1]["type"], "text");
        assert_eq!(blocks[1]["text"], "没签名的思考");

        // 标记了 allow_empty_signature 的端点：无签名块按空签名形态保留
        let marked = AnthropicClient::convert_messages(&msgs, false, true, true);
        let blocks = marked[0]["content"].as_array().expect("多块内容为数组形态");
        assert_eq!(blocks[1]["type"], "thinking");
        assert_eq!(blocks[1]["signature"], "");

        // 短途请求（摘要）不回传思考：剥离后只剩单个文本块，按既有规则简化为字符串
        let stripped = AnthropicClient::convert_messages(&msgs, false, false, false);
        assert_eq!(stripped[0]["content"], "ok");
    }

    /// 缓存断点：cache=true 时 system / tools / 最后消息三段都带 cache_control；
    /// cache=false（兼容端点降级路径）干净无断点、system 回字符串形态
    #[test]
    fn cache_breakpoints_marked_or_plain() {
        let client = AnthropicClient::new(ProviderConfig::default());
        let msgs = vec![
            ContextMessage {
                role: Role::User,
                content: vec![ContentBlock::Text { text: "hi".into() }],
            },
            ContextMessage {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: "ok".into() }],
            },
        ];
        let tools = vec![
            serde_json::json!({ "name": "a" }),
            serde_json::json!({ "name": "b" }),
        ];
        let opts = GenerationOptions::default();

        let cached = client.build_body("m", "SYS", &msgs, false, &tools, 0.7, &opts, true, true);
        let json = serde_json::to_value(&cached).unwrap();
        // system：数组形态 + 断点
        assert_eq!(json["system"][0]["cache_control"]["type"], "ephemeral");
        // tools：末元素带断点，首元素不带
        assert_eq!(json["tools"][1]["cache_control"]["type"], "ephemeral");
        assert!(json["tools"][0].get("cache_control").is_none());
        // 最后一条消息的最后一个块带断点
        assert_eq!(
            json["messages"][1]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );

        let plain = client.build_body("m", "SYS", &msgs, false, &tools, 0.7, &opts, false, true);
        let json = serde_json::to_value(&plain).unwrap();
        assert_eq!(json["system"], "SYS");
        assert!(json["tools"][1].get("cache_control").is_none());
        assert!(
            json["messages"][1]["content"][0]
                .get("cache_control")
                .is_none()
        );
    }

    /// 字符串形态的 content 打断点时转数组形态（断点只能挂块上）；
    /// 空消息列表不打断点、不 panic
    #[test]
    fn cache_breakpoint_on_string_content() {
        let mut messages = vec![serde_json::json!({ "role": "user", "content": "hi" })];
        mark_last_block_cache_breakpoint(&mut messages);
        assert_eq!(messages[0]["content"][0]["type"], "text");
        assert_eq!(messages[0]["content"][0]["text"], "hi");
        assert_eq!(
            messages[0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );

        let mut empty: Vec<serde_json::Value> = vec![];
        mark_last_block_cache_breakpoint(&mut empty);
    }

    #[test]
    fn messages_endpoints_covers_plain_and_v1_forms() {
        // 官方形态（带 /v1）→ 单候选
        assert_eq!(
            AnthropicClient::messages_endpoints("https://api.anthropic.com/v1"),
            vec!["https://api.anthropic.com/v1/messages"]
        );
        // deepseek/智谱兼容形态（不带 /v1）→ 双候选，/v1 变体兜底
        assert_eq!(
            AnthropicClient::messages_endpoints("https://open.bigmodel.cn/api/anthropic"),
            vec![
                "https://open.bigmodel.cn/api/anthropic/messages",
                "https://open.bigmodel.cn/api/anthropic/v1/messages"
            ]
        );
        assert_eq!(
            AnthropicClient::messages_endpoints("https://api.deepseek.com/anthropic/"),
            vec![
                "https://api.deepseek.com/anthropic/messages",
                "https://api.deepseek.com/anthropic/v1/messages"
            ]
        );
    }

    #[test]
    fn is_404_shell_detects_zhipu_wrapped_404() {
        // 智谱 404 壳：HTTP 200 但 body 是错误 JSON
        assert!(is_404_shell_body(
            r#"{"code":500,"msg":"404 NOT_FOUND","success":false}"#
        ));
        // 正常响应：有 content 数组，不算壳
        assert!(!is_404_shell_body(
            r#"{"id":"m1","content":[{"type":"text","text":"hi"}]}"#
        ));
        // 非 JSON body 不算壳
        assert!(!is_404_shell_body("Internal Server Error"));
    }
}
