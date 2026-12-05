//! ProviderError — Provider 层的错误与三家共用的构造入口

use crate::provider::retry::Retryable;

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
    /// 流在途中静默：连接还在，但超过上限一个字节都没收到。服务端不返回也不
    /// 关连接时（半死 TCP、静默丢包的网关），读会永远阻塞，不判死就一直等下去。
    #[error("Provider stream idle for {waited_secs}s: no bytes received")]
    StreamIdle { waited_secs: u64 },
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

/// 429 错误的统一构造：优先读取标准 Retry-After，支持秒数和 HTTP 日期。
/// 缺失或无法解析时返回 None，由调用方使用指数退避。
pub fn rate_limit_error(retry_after: Option<&str>) -> ProviderError {
    ProviderError::RateLimited {
        retry_after_ms: retry_after.and_then(parse_retry_after_ms),
    }
}

/// 从响应头读取 Retry-After，读取本身不消费响应体。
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

impl Retryable for ProviderError {
    fn is_retryable(&self) -> bool {
        match self {
            ProviderError::Network(_) => true,
            ProviderError::RateLimited { .. } => true,
            ProviderError::Api { status, .. } => *status >= 500,
            // 超长不走重试：重试同一条请求必然再失败，恢复在 loop 层（压缩重发）
            ProviderError::ContextTooLong { .. } => false,
            ProviderError::Serialization(_) => false,
            ProviderError::StreamParse(_) => false,
            // 静默断开属于连接层故障：换一条连接重发通常就好了
            ProviderError::StreamIdle { .. } => true,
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

#[cfg(test)]
mod tests {
    use super::*;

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
