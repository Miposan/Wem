//! Provider 类型定义（流式事件 + 错误 + trait）
//!
//! 与具体 API（Chat/Responses/Anthropic）无关的共享类型。
//! 消息模型（Role/ContentBlock/Message）是客户端↔服务端协议，在 wem-protocol。

use async_trait::async_trait;
use wem_protocol::provider::RequestOptions;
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
    ThinkingDelta { text: String },
    Done { usage: TokenUsage },
}

/// Token 用量统计
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

// ─── 客户端构造参数 ─────────────────────────────────────────

/// 端点客户端的构造参数（factory 组装一次，三个 client 共用）。
/// 集中成 struct 的原因：配置项只会越加越多，平铺参数会让构造函数膨胀
/// （RequestOptions 已经是第一次收敛，vision 是第二次）。
#[derive(Debug, Clone, Default)]
pub struct ClientConfig {
    /// API key（空 = ollama/vLLM 等本地 provider 无鉴权）
    pub api_key: String,
    /// API base URL
    pub base_url: String,
    /// 端点默认模型
    pub model: String,
    /// 最大输出 token（两级配置合流后的值）
    pub max_tokens: u32,
    /// 额外 HTTP headers（env 解析后；含 Authorization = 用户接管鉴权）
    pub headers: std::collections::HashMap<String, String>,
    /// 请求选项（两级配置合流产物）
    pub options: RequestOptions,
    /// vision 模型 id 集合（normalize 后；不在集合内的模型投影时图片降级文字）
    pub vision_models: std::collections::HashSet<String>,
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

/// 构造 API 错误的统一入口。401/403 说明 key 配错了（不会自己好），在原始
/// 报错后面补一句怎么修，免得用户对着 "Authentication Fails" 猜半天。
pub fn api_error(status: u16, message: String) -> ProviderError {
    if status == 401 || status == 403 {
        ProviderError::Api {
            status,
            message: format!(
                "{message}（认证失败：检查 API key——wem.json 的 api_key 字段，\
                 或 provider 的 env_key 指向的环境变量是否设置且有效）"
            ),
        }
    } else {
        ProviderError::Api { status, message }
    }
}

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
///
/// temperature / model / overrides 都是「会话级」调用参数（覆盖端点默认），
/// 与构造时烘焙进 client 的端点配置（ClientConfig）相对——三级配置
/// （会话 > provider > 全局）的会话一极全部经参数传递，client 不持有会话状态。
#[async_trait]
pub trait Provider: Send + Sync {
    async fn stream(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&RequestOptions>,
    ) -> Result<StreamResult, ProviderError>;

    async fn complete(
        &self,
        system: &str,
        messages: &[Message],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&RequestOptions>,
    ) -> Result<String, ProviderError>;
}

// ─── 模型名规范化 ──────────────────────────────────────────

// normalize_model 定义在 wem-protocol::provider（模型名规范跟着模型条目定义走），
// 此处经 provider/mod.rs re-export，clients 沿用 super::normalize_model 引用。

// ─── 图片块物化（多模态投影共用）───────────────────────────

/// Image 块物化结果：(MIME 类型, base64 数据)。三协议投影各取所需：
/// - Chat：data URL 内嵌 → {"type":"image_url","image_url":{"url":"data:{mime};base64,{data}"}}
/// - Responses：input_image → {"type":"input_image","image_url":"data:{mime};base64,{data}"}
/// - Anthropic：base64 source → {"type":"image","source":{"type":"base64","media_type":{mime},"data":{data}}}
///
/// 内部模型只存路径（见 message.rs 头注释「多模态规矩」），物化发生在投影时。
pub(super) struct ImageData {
    pub mime: &'static str,
    pub base64: std::sync::Arc<String>,
}

impl ImageData {
    /// data URL 形态（Chat 与 Responses 共用；Anthropic 用 source 三字段，不走这里）
    pub(super) fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.base64)
    }
}

/// 图片物化缓存：(路径, mtime) → base64。历史里的图每轮请求全量重发，
/// 不缓存则每轮重复磁盘 IO + MB 级编码（daemon 多客户端共享 runtime，是停顿源）。
/// mtime 进键防文件被替换后读到旧缓存；条目上限 64，超限全清（防内存无界）。
type ImageCache = std::sync::Mutex<
    std::collections::HashMap<(String, std::time::SystemTime), std::sync::Arc<String>>,
>;
static IMAGE_CACHE: std::sync::OnceLock<ImageCache> = std::sync::OnceLock::new();

/// 读图片文件并 base64 编码（带缓存）；失败（文件被删/移动/扩展名变了）返回错误
/// 文案，调用方降级成 text 块提示模型，不静默丢图。
pub(super) fn read_image_data(path: &str) -> Result<ImageData, String> {
    let mime = ContentBlock::image_media_type(path)
        .ok_or_else(|| "not a recognized image extension".to_string())?;
    use base64::Engine as _;

    let cache = IMAGE_CACHE.get_or_init(Default::default);
    // mtime 可得才走缓存（平台不支持 mtime 时直接读）
    if let Ok(meta) = std::fs::metadata(path)
        && let Ok(mtime) = meta.modified() {
            let key = (path.to_string(), mtime);
            if let Ok(c) = cache.lock()
                && let Some(hit) = c.get(&key) {
                    return Ok(ImageData { mime, base64: hit.clone() });
                }
            let encoded = std::sync::Arc::new(
                base64::engine::general_purpose::STANDARD.encode(
                    std::fs::read(path).map_err(|e| format!("{e}"))?,
                ),
            );
            if let Ok(mut c) = cache.lock() {
                if c.len() >= 64 {
                    c.clear();
                }
                c.insert(key, encoded.clone());
            }
            return Ok(ImageData { mime, base64: encoded });
        }
    let bytes = std::fs::read(path).map_err(|e| format!("{e}"))?;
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

    #[test]
    fn read_image_data_missing_file_is_error() {
        // 缺文件返回 Err（调用方降级 text 块），不 panic
        assert!(read_image_data("definitely/missing/img.png").is_err());
    }

    #[test]
    fn image_data_url_format() {
        let img = ImageData { mime: "image/png", base64: std::sync::Arc::new("QUJD".to_string()) };
        assert_eq!(img.data_url(), "data:image/png;base64,QUJD");
    }
}
