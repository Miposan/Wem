//! Provider 共享 HTTP 客户端。
//!
//! Provider 实例按 Turn 构造，但 TCP/TLS 连接池应该跨 Turn 复用。这里提供
//! 进程级共享的 reqwest Client，并把自定义 header 的应用规则收在一处。

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::{Client, RequestBuilder};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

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
