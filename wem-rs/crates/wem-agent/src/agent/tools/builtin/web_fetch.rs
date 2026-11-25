//! web_fetch — 抓取 URL，把页面转成 markdown 返回。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::web_http::{clip_with_marker, http_client, validate_url};
use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// 响应体读取上限（HTML 源码可达数 MB，超限截断防内存放大）
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Web 自身的内容上限；执行链仍会对超限正文做统一落盘。
const MAX_OUTPUT_CHARS: usize = 40_000;

pub(crate) fn register(reg: &crate::agent::tools::layer::registry::ToolRegistry) {
    match http_client() {
        Ok(client) => reg.register_in(
            crate::agent::source_id::SourceId::builtin("web"),
            std::sync::Arc::new(WebFetch { client }),
        ),
        Err(error) => tracing::error!(%error, "web_fetch registration skipped"),
    }
}

pub(crate) struct WebFetch {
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
         is online rather than in the folder.\n\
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
    Ok(clip_with_marker(&content, MAX_OUTPUT_CHARS))
}
