//! Provider 类型定义（流式事件 + 错误 + trait）
//!
//! 与具体 API（Chat/Responses/Anthropic）无关的共享类型。
//! 消息模型（Role/ContentBlock/Message）是客户端↔服务端协议，在 wem-protocol。

use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use wem_protocol::agent::provider::WireApi;

// 消息模型（协议类型，re-export）
pub use wem_protocol::agent::message::{ContentBlock, Message, ProviderMessage, Role};

// ─── 工具定义 ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

// ─── 模型生成事件 ─────────────────────────────────────────

/// Provider 统一输出的模型生成事件。事件可能来自流式响应，也可能由一次性响应拆分而来。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GenerationEvent {
    TextDelta {
        text: String,
    },
    ToolCallBegin {
        id: String,
        name: String,
    },
    ToolCallDelta {
        id: String,
        args_json: String,
    },
    ToolCallEnd {
        id: String,
    },
    ThinkingDelta {
        text: String,
    },
    /// 思考块的签名（Anthropic 系：签名在生成过程中单独送一次；捕获后随
    /// Thinking 块落盘，回传时原样带回）
    ThinkingSignature {
        signature: String,
    },
    Done {
        usage: TokenUsage,
    },
}

/// Token 用量统计
///
/// 字段口径（各 provider 在解析时归一到这里，消费方不按 provider 区分）：
/// - input_tokens：本次请求的完整 prompt token 数——包含命中缓存与写入
///   缓存的部分（Anthropic 的 usage.input_tokens 不含这两项，解析时相加）
/// - cached_input_tokens：其中命中缓存的部分（input_tokens 的子集）
/// - cache_creation_input_tokens：其中写入缓存的部分（Anthropic 系）
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    #[serde(default)]
    pub cached_input_tokens: u32,
    #[serde(default)]
    pub cache_creation_input_tokens: u32,
}

/// 协议里的请求用量：事件带给界面的那一份
impl From<TokenUsage> for wem_protocol::RequestUsage {
    fn from(usage: TokenUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cached_input_tokens: usage.cached_input_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
        }
    }
}

impl TokenUsage {
    /// Some compatible proxies return an empty usage object. Treating that as a
    /// real zero would replace a valid local context estimate with 0%.
    pub fn has_any(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cached_input_tokens > 0
            || self.cache_creation_input_tokens > 0
    }

    /// 从 Anthropic 口径的原始分量构造：Anthropic 的 input_tokens 不含
    /// 命中与写入缓存的部分，这里归一成「完整 prompt 数」——这是 TokenUsage
    /// 的唯一口径，解析器一律经这里构造，别在外面各自相加
    pub fn from_anthropic_parts(
        raw_input_tokens: u32,
        cached_input_tokens: u32,
        cache_creation_input_tokens: u32,
        output_tokens: u32,
    ) -> Self {
        Self {
            input_tokens: raw_input_tokens
                .saturating_add(cached_input_tokens)
                .saturating_add(cache_creation_input_tokens),
            output_tokens,
            cached_input_tokens,
            cache_creation_input_tokens,
        }
    }
}

// ─── Provider 构造参数 ──────────────────────────────────────

/// Provider 的完整配置（每个 Turn 开始时解析一次，三个 wire 实现共用）。
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    /// 协议类型，同时决定使用哪个 Provider 实现
    pub wire: WireApi,
    /// API key（空 = ollama/vLLM 等本地 provider 无鉴权）
    pub api_key: String,
    /// API base URL
    pub base_url: String,
    /// 本 Turn 使用的模型
    pub model: String,
    /// 最大输出 token（两级配置合流后的值）
    pub max_tokens: u32,
    /// 额外 HTTP headers（env 解析后；含 Authorization = 用户接管鉴权）
    pub http_headers: std::collections::HashMap<String, String>,
    /// 采样温度；端点模板未指定时，由 Turn 开始时写入会话温度
    pub temperature: Option<f32>,
    /// 思考强度（Chat → reasoning_effort；Responses → reasoning.effort；
    /// Anthropic → output_config.effort）
    pub reasoning_effort: Option<String>,
    /// 思考模式开关（Chat → thinking.type；Anthropic → 发/不发 thinking；
    /// Responses 无开关）
    pub thinking_enabled: Option<bool>,
    /// 思考预算（Anthropic → thinking.budget_tokens；其他协议忽略）
    pub thinking_budget: Option<u32>,
    /// vision 模型 id 集合（normalize 后；不在集合内的模型投影时图片降级文字）
    pub vision_models: std::collections::HashSet<String>,
    /// 思考回传用空签名形态（对齐 Pi 的 compat.allowEmptySignature）：
    /// false（默认）时无签名思考块投影成普通文本；true 时按 signature:"" 保留
    pub allow_empty_signature: bool,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            wire: WireApi::Chat,
            api_key: String::new(),
            base_url: String::new(),
            model: String::new(),
            max_tokens: 16_384,
            http_headers: Default::default(),
            temperature: None,
            reasoning_effort: None,
            thinking_enabled: None,
            thinking_budget: None,
            vision_models: Default::default(),
            allow_empty_signature: false,
        }
    }
}

impl ProviderConfig {
    /// 把会话在 Turn 开始时选定的模型和生成参数写入配置。
    /// 会话未设置 thinking 时沿用端点默认。
    pub fn for_turn(mut self, model: String, temperature: f32, thinking: Option<&str>) -> Self {
        self.model = model;
        if self.temperature.is_none() {
            self.temperature = Some(temperature);
        }
        match thinking {
            Some("off") => {
                self.thinking_enabled = Some(false);
                self.reasoning_effort = None;
            }
            Some(level @ ("low" | "medium" | "high")) => {
                self.thinking_enabled = Some(true);
                self.reasoning_effort = Some(level.to_string());
            }
            _ => {}
        }
        self
    }
}

// ─── Provider trait + 错误 ─────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("Network error: {0}")]
    Network(String),
    #[error("API error (status {status}): {message}")]
    Api {
        status: u16,
        message: String,
        /// 服务端建议的重试间隔（Retry-After）。过载（529）与部分 5xx 也会给；
        /// 没有就为空，退回指数退避
        retry_after_ms: Option<u64>,
    },
    #[error("Rate limited, retry after {retry_after_ms:?}ms")]
    RateLimited { retry_after_ms: Option<u64> },
    /// 上下文超长（provider 明确报告）。不是重试错误，由 loop 层压缩上下文后重发。
    #[error("Context too long: {message}")]
    ContextTooLong { message: String },
    #[error("Serialization error: {0}")]
    Serialization(String),
    #[error("Stream parse error: {0}")]
    StreamParse(String),
}

/// 保留网络错误的完整 source chain。reqwest 顶层错误经常只有
/// "error sending request"，连接失败、TLS、代理和超时原因藏在 source 里。
pub fn network_error<E: std::error::Error>(error: E) -> ProviderError {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        message.push_str(": ");
        message.push_str(&error.to_string());
        source = error.source();
    }
    ProviderError::Network(message)
}

/// 上下文超长的报文特征（小写包含匹配）。三家协议的措辞：
/// Anthropic "prompt is too long"；OpenAI 兼容与 DeepSeek "maximum context
/// length" / "context_length_exceeded"；个别兼容端点 "too many tokens"
const CONTEXT_TOO_LONG_MARKERS: &[&str] = &[
    "prompt is too long",
    "context_length_exceeded",
    "maximum context length",
    "too many tokens",
    "reduce the length of the messages",
];

/// 400/413 的报文是否描述上下文超长（限定状态码防误伤）
fn looks_like_context_too_long(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    CONTEXT_TOO_LONG_MARKERS.iter().any(|m| lower.contains(m))
}

pub type GenerationEventStream =
    Pin<Box<dyn Stream<Item = Result<GenerationEvent, ProviderError>> + Send>>;

/// 构造 API 错误的统一入口。401/403 说明 key 配错了（不会自己好），在原始
/// 报错后面补一句怎么修，免得用户对着 "Authentication Fails" 猜半天。
pub fn api_error(status: u16, message: String) -> ProviderError {
    api_error_with_retry_after(status, None, message)
}

/// 同 api_error，但保留 Retry-After 建议：529 过载会带，重试层据此等待，
/// 而不是盲退避
pub fn api_error_with_retry_after(
    status: u16,
    retry_after: Option<&str>,
    message: String,
) -> ProviderError {
    if (status == 400 || status == 413) && looks_like_context_too_long(&message) {
        return ProviderError::ContextTooLong { message };
    }
    if status == 401 || status == 403 {
        ProviderError::Api {
            status,
            message: format!(
                "{message}（认证失败：检查 API key——wem.json 的 api_key 字段，\
                 或 provider 的 env_key 指向的环境变量是否设置且有效）"
            ),
            retry_after_ms: retry_after.and_then(parse_retry_after_ms),
        }
    } else {
        ProviderError::Api {
            status,
            message,
            retry_after_ms: retry_after.and_then(parse_retry_after_ms),
        }
    }
}

/// 429 错误的统一构造：优先读取标准 `Retry-After`，支持秒数和 HTTP 日期。
/// 缺失或无法解析时返回 None，由调用方使用指数退避。
pub fn rate_limit_error(retry_after: Option<&str>) -> ProviderError {
    ProviderError::RateLimited {
        retry_after_ms: retry_after.and_then(parse_retry_after_ms),
    }
}

/// 从响应头读取 `Retry-After`，读取本身不消费响应体。
pub fn response_retry_after(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

fn parse_retry_after_ms(value: &str) -> Option<u64> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds.saturating_mul(1000));
    }
    let deadline = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let millis = deadline
        .with_timezone(&chrono::Utc)
        .signed_duration_since(chrono::Utc::now())
        .num_milliseconds();
    Some(millis.max(0) as u64)
}

impl super::retry::Retryable for ProviderError {
    fn is_retryable(&self) -> bool {
        match self {
            ProviderError::Network(_) => true,
            ProviderError::RateLimited { .. } => true,
            ProviderError::Api { status, .. } => *status >= 500,
            // 超长不走重试：重试同一条请求必然再失败，恢复在 loop 层（压缩重发）
            ProviderError::ContextTooLong { .. } => false,
            ProviderError::Serialization(_) => false,
            ProviderError::StreamParse(_) => false,
        }
    }

    fn retry_after(&self) -> Option<std::time::Duration> {
        match self {
            ProviderError::RateLimited {
                retry_after_ms: Some(ms),
            }
            | ProviderError::Api {
                retry_after_ms: Some(ms),
                ..
            } => Some(std::time::Duration::from_millis(*ms)),
            _ => None,
        }
    }
}

/// Provider 必须实现的接口
///
/// 模型与生成参数已经包含在构造时的 ProviderConfig 中。一个实例对应一份
/// Turn 配置快照，Step 之间不会重新读取会话设置。
#[async_trait]
pub trait Provider: Send + Sync {
    /// 发起流式生成，返回可继续读取的生成事件流。
    async fn stream_generation(
        &self,
        system: &str,
        messages: &[ProviderMessage],
        tools: &[ToolDef],
    ) -> Result<GenerationEventStream, ProviderError>;

    /// 一次性生成：等完整文本再返回。
    ///
    /// 与流式接口同形（system + messages + tools）：摘要这类调用要复用前缀
    /// 缓存，工具定义必须一致——缓存按 tools → system → messages 比对，
    /// 少带一段，后面整段历史都按全价重算
    async fn complete_generation(
        &self,
        system: &str,
        messages: &[ProviderMessage],
        tools: &[ToolDef],
    ) -> Result<String, ProviderError>;
}

// ─── 模型名规范化 ──────────────────────────────────────────

// normalize_model 定义在 wem-protocol::provider（模型名规范跟着模型条目定义走），
// 此处经 provider/mod.rs re-export，各 wire 实现沿用 super::normalize_model 引用。

// ─── 图片块物化（多模态投影共用）───────────────────────────

/// Image 块物化结果：(MIME 类型, base64 数据)。三协议投影各取所需：
/// - Chat：data URL 内嵌 → {"type":"image_url","image_url":{"url":"data:{mime};base64,{data}"}}
/// - Responses：input_image → {"type":"input_image","image_url":"data:{mime};base64,{data}"}
/// - Anthropic：base64 source → {"type":"image","source":{"type":"base64","media_type":{mime},"data":{data}}}
///
/// 内部模型只存路径（见 message.rs 头注释「多模态规矩」），物化发生在投影时。
/// mime 是 String 而非 'static：超限缩放后重编码为 PNG，mime 动态
pub(super) struct ImageData {
    pub mime: String,
    pub base64: std::sync::Arc<String>,
}

impl ImageData {
    /// data URL 形态（Chat 与 Responses 共用；Anthropic 用 source 三字段，不走这里）
    pub(super) fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.base64)
    }
}

/// 图片物化缓存：(路径, mtime) → (mime, base64)。历史里的图每轮请求全量重发，
/// 不缓存则每轮重复磁盘 IO + MB 级编码（daemon 多客户端共享 runtime，是停顿源）。
/// mtime 进键防文件被替换后读到旧缓存；条目上限 64，超限全清（防内存无界）。
type ImageCache = std::sync::Mutex<
    std::collections::HashMap<(String, std::time::SystemTime), (String, std::sync::Arc<String>)>,
>;
static IMAGE_CACHE: std::sync::OnceLock<ImageCache> = std::sync::OnceLock::new();

/// 载荷上限（base64 后超 Anthropic 5MB 会被拒；原始字节 ×4/3 膨胀，
/// 3.75MB 原始 ≈ 5MB base64）
const MAX_IMAGE_BYTES: u64 = 3_932_160; // 3.75 MB
/// 长边上限（Anthropic 推荐 1568px；超过视觉收益递减且载荷膨胀）
const MAX_IMAGE_DIM: u32 = 1568;

/// 超限图片缩放重编码：长边压到 1568px、输出 PNG。解码失败返回 None
///（个别奇特格式退回原数据交给端点报错，不静默吞图）
fn downscale_to_png(raw: &[u8]) -> Option<(String, Vec<u8>)> {
    let img = image::load_from_memory(raw).ok()?;
    let (w, h) = (img.width(), img.height());
    let img = if w.max(h) > MAX_IMAGE_DIM {
        let ratio = MAX_IMAGE_DIM as f32 / w.max(h) as f32;
        img.resize(
            ((w as f32 * ratio) as u32).max(1),
            ((h as f32 * ratio) as u32).max(1),
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        img
    };
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(("image/png".to_string(), out.into_inner()))
}

/// 读图片文件并 base64 编码（带缓存）。超限（字节数超载荷）先缩放重编码为
/// PNG——多模态投影的统一防线：用户贴大图不再报错让模型自救。失败（文件被
/// 删/移动/扩展名变了）返回错误文案，调用方降级成 text 块，不静默丢图。
pub(super) fn read_image_data(path: &str) -> Result<ImageData, String> {
    let ext_mime = ContentBlock::image_media_type(path)
        .ok_or_else(|| "not a recognized image extension".to_string())?;
    use base64::Engine as _;

    // 读 + 超限缩放（mime 随缩放结果变）
    let load = || -> Result<(String, Vec<u8>), String> {
        let raw = std::fs::read(path).map_err(|e| format!("{e}"))?;
        if raw.len() as u64 > MAX_IMAGE_BYTES
            && let Some((mime, png)) = downscale_to_png(&raw)
        {
            return Ok((mime, png));
        }
        Ok((ext_mime.to_string(), raw))
    };

    let cache = IMAGE_CACHE.get_or_init(Default::default);
    // mtime 可得才走缓存（平台不支持 mtime 时直接读）
    if let Ok(meta) = std::fs::metadata(path)
        && let Ok(mtime) = meta.modified()
    {
        let key = (path.to_string(), mtime);
        if let Ok(c) = cache.lock()
            && let Some((mime, b64)) = c.get(&key)
        {
            return Ok(ImageData {
                mime: mime.clone(),
                base64: b64.clone(),
            });
        }
        let (mime, bytes) = load()?;
        let encoded = std::sync::Arc::new(base64::engine::general_purpose::STANDARD.encode(bytes));
        if let Ok(mut c) = cache.lock() {
            if c.len() >= 64 {
                c.clear();
            }
            c.insert(key, (mime.clone(), encoded.clone()));
        }
        return Ok(ImageData {
            mime,
            base64: encoded,
        });
    }
    let (mime, bytes) = load()?;
    Ok(ImageData {
        mime,
        base64: std::sync::Arc::new(base64::engine::general_purpose::STANDARD.encode(bytes)),
    })
}

/// 图片物化失败的降级文案（各协议自行包进自己的 text 块形状）
pub(super) fn image_unavailable_text(path: &str, err: &str) -> String {
    format!("[image unavailable: {path} ({err})]")
}

/// 非 vision 模型的图片降级文案（模型收到的文字占位；发图会 400，宁可降级）
pub(super) fn no_vision_text() -> String {
    "[image omitted: this model has no vision support]".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::provider::retry::Retryable;

    /// 529 过载必须可重试：它就是「稍后再试」的信号，不是失败
    #[test]
    fn overloaded_529_is_retryable() {
        let e = api_error(529, "overloaded".into());
        assert!(e.is_retryable(), "529 属于 5xx，应走重试");
    }

    /// 5xx 带 Retry-After 时保留建议值：重试层据此等待，不盲退避
    #[test]
    fn api_error_keeps_retry_after() {
        let e = api_error_with_retry_after(529, Some("3"), "overloaded".into());
        assert_eq!(
            e.retry_after(),
            Some(std::time::Duration::from_secs(3)),
            "Retry-After 应透传给重试层"
        );
        let e = api_error_with_retry_after(529, None, "overloaded".into());
        assert_eq!(e.retry_after(), None, "没有建议就退回指数退避");
    }

    #[test]
    fn turn_settings_are_baked_into_provider_config() {
        let config = ProviderConfig {
            reasoning_effort: Some("max".into()),
            thinking_enabled: Some(true),
            thinking_budget: Some(4096),
            ..ProviderConfig::default()
        };

        let off = config.clone().for_turn("glm-5".into(), 0.7, Some("off"));
        assert_eq!(off.model, "glm-5");
        assert_eq!(off.temperature, Some(0.7));
        assert_eq!(off.thinking_enabled, Some(false));
        assert_eq!(off.reasoning_effort, None);
        assert_eq!(off.thinking_budget, Some(4096));

        let high = config.for_turn("glm-5".into(), 0.2, Some("high"));
        assert_eq!(high.thinking_enabled, Some(true));
        assert_eq!(high.reasoning_effort.as_deref(), Some("high"));

        let endpoint_fixed = ProviderConfig {
            temperature: Some(0.4),
            ..ProviderConfig::default()
        }
        .for_turn("glm-5".into(), 0.8, None);
        assert_eq!(endpoint_fixed.temperature, Some(0.4));
    }

    #[test]
    fn read_image_data_missing_file_is_error() {
        // 缺文件返回 Err（调用方降级 text 块），不 panic
        assert!(read_image_data("definitely/missing/img.png").is_err());
    }

    #[test]
    fn image_data_url_format() {
        let img = ImageData {
            mime: "image/png".to_string(),
            base64: std::sync::Arc::new("QUJD".to_string()),
        };
        assert_eq!(img.data_url(), "data:image/png;base64,QUJD");
    }

    /// 超窗识别：三家协议措辞命中；普通 400 与非 400 不误判
    #[test]
    fn api_error_classifies_context_too_long() {
        // Anthropic 措辞
        let e = api_error(
            400,
            "prompt is too long: 210000 tokens > 200000 maximum".into(),
        );
        assert!(matches!(e, ProviderError::ContextTooLong { .. }), "{e:?}");
        // OpenAI / DeepSeek 兼容措辞
        let e = api_error(
            400,
            "This model's maximum context length is 65536 tokens".into(),
        );
        assert!(matches!(e, ProviderError::ContextTooLong { .. }), "{e:?}");
        // 普通 400 不误判
        let e = api_error(400, "invalid model name".into());
        assert!(matches!(e, ProviderError::Api { .. }), "{e:?}");
        // 关键词出现在非 400 状态码下不误判（防瞎猜）
        let e = api_error(500, "maximum context length".into());
        assert!(matches!(e, ProviderError::Api { .. }), "{e:?}");
        // 413 也算（个别端点用 Request Entity Too Large）
        let e = api_error(413, "context_length_exceeded".into());
        assert!(matches!(e, ProviderError::ContextTooLong { .. }), "{e:?}");
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        let ProviderError::RateLimited { retry_after_ms } = rate_limit_error(Some("7")) else {
            panic!("expected rate limit error");
        };
        assert_eq!(retry_after_ms, Some(7000));

        let future = (chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc2822();
        let ProviderError::RateLimited { retry_after_ms } = rate_limit_error(Some(&future)) else {
            panic!("expected rate limit error");
        };
        assert!(retry_after_ms.is_some_and(|ms| ms > 0));
    }

    #[test]
    fn retry_after_missing_or_invalid_uses_backoff() {
        let ProviderError::RateLimited { retry_after_ms } = rate_limit_error(None) else {
            panic!("expected rate limit error");
        };
        assert_eq!(retry_after_ms, None);

        let ProviderError::RateLimited { retry_after_ms } = rate_limit_error(Some("not-a-time"))
        else {
            panic!("expected rate limit error");
        };
        assert_eq!(retry_after_ms, None);
    }
}
