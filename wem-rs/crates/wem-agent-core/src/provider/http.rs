//! Provider 共享 HTTP 客户端。
//!
//! Provider 实例按 Turn 构造，但 TCP/TLS 连接池应该跨 Turn 复用。这里提供
//! 进程级共享的 reqwest Client，并把自定义 header 的应用规则收在一处。

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::{Client, RequestBuilder};

use crate::provider::{GenerationEvent, GenerationEventStream, ProviderError};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// 等第一个字节的上限。推理模型可能长时间思考，期间只有 SSE 的保活注释，
/// 所以给得宽；超过它说明请求根本没被接住。
const STREAM_FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(300);

/// 两个 chunk 之间的空闲上限。正常流式输出几乎连续，两分钟没有任何字节只能
/// 是连接已经半死——服务端既不返回也不关连接时，读会永远阻塞在那里。
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

pub fn shared_client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .tcp_nodelay(true)
            .build()
            .expect("reqwest default TLS HTTP client must build")
    })
}

/// header 名和值是否都能进入 HTTP 请求。配置装配层用它提前诊断错误。
pub fn is_valid_header(name: &str, value: &str) -> bool {
    reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_ok()
        && reqwest::header::HeaderValue::from_str(value).is_ok()
}

/// 应用 provider 级自定义 headers。调用前的装配层已保证 header 合法。
pub fn apply_headers(request: RequestBuilder, headers: &HashMap<String, String>) -> RequestBuilder {
    headers.iter().fold(request, |request, (name, value)| {
        debug_assert!(
            is_valid_header(name, value),
            "provider header validated during assembly: {name}"
        );
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            request.header(name, value)
        } else {
            request
        }
    })
}

/// 发送 Provider 请求并统一 HTTP 状态映射。协议差异留在 body/parser；
/// 429、retry-after、认证失败和普通 API 错误只有这一处。
pub async fn send(request: RequestBuilder) -> Result<reqwest::Response, ProviderError> {
    let response = request
        .send()
        .await
        .map_err(crate::provider::network_error)?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let code = status.as_u16();
    let retry_after = crate::provider::response_retry_after(&response);
    let body = response.text().await.unwrap_or_default();
    Err(status_error(code, retry_after.as_deref(), body))
}

/// 非 2xx 的统一错误映射：429 携带建议重试间隔，其余按 API 错误。
/// 手动检查状态码的调用方（如 Anthropic 的 cache_control 重试分支）复用它。
pub fn status_error(code: u16, retry_after: Option<&str>, body: String) -> ProviderError {
    if code == 429 {
        crate::provider::rate_limit_error(retry_after)
    } else {
        // 529 过载与部分 5xx 也带 Retry-After：留给重试层，别在这里丢掉
        crate::provider::api_error_with_retry_after(code, retry_after, body)
    }
}

pub fn sse_stream<F>(response: reqwest::Response, mut parse: F) -> GenerationEventStream
where
    F: FnMut(&str) -> Vec<Result<GenerationEvent, ProviderError>> + Send + 'static,
{
    // 在字节层计时而不是事件层：SSE 的保活注释被解析器当非事件跳过，
    // 按事件计时会把正常的长时间思考误判成断流
    let timed = futures::stream::unfold(
        (Box::pin(response.bytes_stream()), true, false),
        |(mut stream, first, done)| async move {
            if done {
                return None;
            }
            let limit = if first {
                STREAM_FIRST_BYTE_TIMEOUT
            } else {
                STREAM_IDLE_TIMEOUT
            };
            let item = match tokio::time::timeout(limit, stream.next()).await {
                Ok(Some(Ok(bytes))) => Ok(bytes),
                Ok(Some(Err(error))) => Err(crate::provider::network_error(error)),
                Ok(None) => return None,
                Err(_) => Err(ProviderError::StreamIdle {
                    waited_secs: limit.as_secs(),
                }),
            };
            let first = false;
            let done = item.is_err();
            Some((item, (stream, first, done)))
        },
    );

    let stream = timed.eventsource().flat_map(move |item| {
        let events = match item {
            Ok(event) => parse(&event.data),
            // 传输层的错误已经是 ProviderError；解析层的（非法 UTF8、坏帧）
            // 归到 StreamParse，不重试——同一条坏流重发也还是坏的
            Err(eventsource_stream::EventStreamError::Transport(error)) => vec![Err(error)],
            Err(other) => vec![Err(ProviderError::StreamParse(other.to_string()))],
        };
        futures::stream::iter(events)
    });
    Box::pin(stream)
}
