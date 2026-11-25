//! web_search — Tavily 搜索；未配置 key 时不注册（模型不可见）。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::web_http::{clip_with_marker, http_client};
use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// 单条搜索结果的摘要截断
const MAX_SNIPPET_CHARS: usize = 500;

pub(crate) struct WebSearch {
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
    pub(crate) fn from_search_config(ws: &wem_protocol::config::WebSearchConfig) -> Option<Self> {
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
                clip_with_marker(&r.content, MAX_SNIPPET_CHARS)
            ));
        }
        ToolResult::ok(out.trim_end().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tavily_response_parses() {
        let json = r#"{"results":[{"title":"T","url":"https://x","content":"C"}]}"#;
        let r: TavilyResponse = serde_json::from_str(json).unwrap();
        assert_eq!(r.results.len(), 1);
        assert_eq!(r.results[0].title, "T");
    }
}
