//! web_ops — 网络工具（web_fetch / web_search）
//!
//! web_fetch：抓取 URL 转 markdown 返回。HTML 标签噪音会吃掉数倍 token，
//! 必须转换后给模型（htmd：保留标题/列表/代码块/链接结构）。
//! web_search：Tavily 搜索。需在 wem.json [agent].web_search 配置 env_key；
//! 未配置或环境变量缺 key 时不注册（模型不可见，避免无效调用）。

use std::sync::Arc;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// 响应体读取上限（HTML 源码可达数 MB，超限截断防内存放大）
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// 输出截断长度（超长页面截断；executor 的 max_result_chars 是第二道兜底）
const MAX_OUTPUT_CHARS: usize = 40_000;
/// 单条搜索结果的摘要截断
const MAX_SNIPPET_CHARS: usize = 500;
const REQUEST_TIMEOUT_SECS: u64 = 30;

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(REQUEST_TIMEOUT_SECS))
        // 重定向目标同样过私网检查——公网 URL 302 到内网是绕过首查的常规路径
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if is_blocked_host(attempt.url().host_str().unwrap_or("")) {
                return attempt.error("redirect to private/loopback address blocked");
            }
            attempt.follow()
        }))
        .build()
        .map_err(|e| format!("HTTP client build failed: {e}"))
}

// ─── web_fetch ─────────────────────────────────────────────────

pub struct WebFetch {
    client: reqwest::Client,
}

#[derive(Deserialize, JsonSchema)]
struct WebFetchArgs {
    /// 要抓取的 URL（必须是 http/https）
    url: String,
}

#[async_trait]
impl Tool for WebFetch {
    fn name(&self) -> &str {
        "web_fetch"
    }

    fn description(&self) -> &str {
        "Fetch a URL over http/https and return the page content converted to markdown"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<WebFetchArgs>()
    }

    fn prompt(&self) -> &str {
        "Fetch a web page and get its content as clean markdown.\n\
         **When to use**: Reading docs, blog posts, or any public page when the answer \
         is online rather than in the workspace.\n\
         Large pages are truncated; non-HTML responses (JSON/plain text) are returned as-is."
    }

    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("?");
        if result.is_error() {
            format!("抓取 {url} 失败")
        } else {
            format!("抓取 {url}")
        }
    }
    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool {
        true
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolResult {
        let args: WebFetchArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {e}")),
        };
        match fetch_url(&self.client, &args.url).await {
            Ok(text) => ToolResult::ok(text),
            Err(e) => ToolResult::soft_error(e),
        }
    }
}

/// URL 安全校验：仅放行 http/https，且目标不能是私网/环回/链路本地地址。
/// web_fetch 按只读工具放行（无逐次审批），而模型可能被页面内容诱导抓取
/// 内网端点（云元数据、本机服务）——这是字面地址层面的 SSRF 硬拦截；
/// 域名解析到私网（DNS rebinding）不在本层防护范围。
fn validate_url(raw: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(raw.trim()).map_err(|e| format!("Invalid URL ({e}): {raw}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("URL scheme must be http/https, got: {other}")),
    }
    if is_blocked_host(url.host_str().unwrap_or("")) {
        return Err(format!(
            "Blocked: {raw} targets a private/loopback/link-local address"
        ));
    }
    Ok(url)
}

/// 目标主机是否被拦截（localhost 或字面私网 IP；普通域名放行）
fn is_blocked_host(host: &str) -> bool {
    // host_str 对 IPv6 字面量带方括号（[::1]），parse 前剥掉
    let h = host.trim_matches(['.', '[', ']']).to_ascii_lowercase();
    if h.is_empty() || h == "localhost" {
        return true;
    }
    h.parse::<std::net::IpAddr>()
        .map(is_private_ip)
        .unwrap_or(false)
}

/// 私网/环回/链路本地/未指定地址（云元数据 169.254.169.254 在链路本地段内）
fn is_private_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
}

async fn fetch_url(client: &reqwest::Client, raw: &str) -> Result<String, String> {
    let url = validate_url(raw)?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Request failed: {e}"))?;
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }

    // 限流读取：累计超 MAX_BODY_BYTES 即停（不 trust Content-Length）
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Read body failed: {e}"))?
    {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            body.extend_from_slice(&chunk[..MAX_BODY_BYTES - body.len()]);
            break;
        }
        body.extend_from_slice(&chunk);
    }
    let raw = String::from_utf8_lossy(&body).into_owned();

    // HTML → markdown；非 HTML（json/plain 等）原样返回
    let content = if content_type.contains("html") {
        htmd::convert(&raw).map_err(|e| format!("HTML to markdown conversion failed: {e}"))?
    } else {
        raw
    };
    Ok(truncate_chars(&content, MAX_OUTPUT_CHARS))
}

// ─── web_search（Tavily）───────────────────────────────────────

pub struct WebSearch {
    client: reqwest::Client,
    api_key: String,
    max_results: usize,
}

#[derive(Deserialize, JsonSchema)]
struct WebSearchArgs {
    /// 搜索关键词
    query: String,
}

/// Tavily 响应中的单条结果
#[derive(Deserialize)]
struct TavilyResult {
    title: String,
    url: String,
    content: String,
}

#[derive(Deserialize)]
struct TavilyResponse {
    #[serde(default)]
    results: Vec<TavilyResult>,
}

impl WebSearch {
    /// 按配置构造：配置存在且 env_key 指向的环境变量非空才返回 Some（否则不注册）。
    pub fn from_search_config(ws: &wem_protocol::config::WebSearchConfig) -> Option<Self> {
        let api_key = std::env::var(&ws.env_key).ok()?;
        if api_key.trim().is_empty() {
            return None;
        }
        Some(Self {
            client: http_client().ok()?,
            api_key,
            max_results: ws.max_results,
        })
    }
}

#[async_trait]
impl Tool for WebSearch {
    fn name(&self) -> &str {
        "web_search"
    }

    fn description(&self) -> &str {
        "Search the web and return a list of results with titles, URLs, and snippets"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<WebSearchArgs>()
    }

    fn prompt(&self) -> &str {
        "Search the web with a query and get top results (title, URL, snippet).\n\
         **When to use**: Facts too recent for your training data, or when you need \
         to find the right page before fetching it with web_fetch.\n\
         Use web_fetch on a result URL when you need the full page content."
    }

    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("?");
        if result.is_error() {
            format!("搜索「{q}」失败")
        } else {
            format!("搜索「{q}」")
        }
    }
    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool {
        true
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolResult {
        let args: WebSearchArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {e}")),
        };
        let resp = match self
            .client
            .post("https://api.tavily.com/search")
            .bearer_auth(&self.api_key)
            .json(&serde_json::json!({
                "query": args.query,
                "max_results": self.max_results,
            }))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return ToolResult::soft_error(format!("Search request failed: {e}")),
        };

        let status = resp.status();
        if !status.is_success() {
            return ToolResult::soft_error(format!("Search API returned HTTP {status}"));
        }
        let tavily: TavilyResponse = match resp.json().await {
            Ok(r) => r,
            Err(e) => return ToolResult::soft_error(format!("Bad search response: {e}")),
        };
        if tavily.results.is_empty() {
            return ToolResult::ok("No results found.");
        }

        let mut out = String::new();
        for (i, r) in tavily.results.iter().enumerate() {
            out.push_str(&format!(
                "{}. {}\n   {}\n   {}\n\n",
                i + 1,
                r.title,
                r.url,
                truncate_chars(&r.content, MAX_SNIPPET_CHARS)
            ));
        }
        ToolResult::ok(out.trim_end().to_string())
    }
}

// ─── 共享 ──────────────────────────────────────────────────────

/// 字符级截断（UTF-8 边界安全；截断时追加标记）
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("\n[truncated]");
    out
}

// ─── 注册 ──────────────────────────────────────────────────────

/// 注册网络工具：web_fetch 恒注册；web_search 按配置（未配置 env_key 则模型不可见）
pub fn register_web_fetch(registry: &mut super::registry::ToolRegistry) {
    match http_client() {
        Ok(client) => registry.register_in(
            super::ToolAppId::builtin("web"),
            Arc::new(WebFetch { client }),
        ),
        Err(error) => tracing::error!(%error, "web_fetch registration skipped"),
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_rejects_non_http_schemes() {
        assert!(validate_url("https://example.com").is_ok());
        assert!(validate_url(" http://example.com ").is_ok());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("ftp://example.com").is_err());
        assert!(validate_url("javascript:alert(1)").is_err());
        assert!(validate_url("").is_err());
    }

    #[test]
    fn url_validation_blocks_private_targets() {
        // 云元数据 / 本机服务 / 内网段：字面地址硬拦截
        assert!(validate_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(validate_url("http://localhost:8080/admin").is_err());
        assert!(validate_url("http://127.0.0.1:11434/v1").is_err());
        assert!(validate_url("http://192.168.1.1/router").is_err());
        assert!(validate_url("http://10.0.0.5:9000").is_err());
        assert!(validate_url("http://[::1]:8080/").is_err());
        // 普通域名放行
        assert!(validate_url("https://example.com/docs").is_ok());
    }

    #[test]
    fn truncate_respects_char_boundaries_and_marks() {
        assert_eq!(truncate_chars("abc", 5), "abc");
        let long = "你好世界".repeat(100); // 多字节字符
        let out = truncate_chars(&long, 10);
        assert!(out.starts_with("你好世界你好世界"));
        assert!(out.ends_with("[truncated]"));
    }

    #[test]
    fn tavily_response_parses() {
        let json = r#"{"results":[{"title":"T","url":"https://x","content":"C"}]}"#;
        let r: TavilyResponse = serde_json::from_str(json).unwrap();
        assert_eq!(r.results.len(), 1);
        assert_eq!(r.results[0].title, "T");
    }
}
