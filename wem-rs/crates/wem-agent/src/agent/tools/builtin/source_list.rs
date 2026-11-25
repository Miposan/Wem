//! source_list — 列出来源、状态，以及每个来源为什么不在本轮工具集里。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::tools::{Tool, ToolContext, ToolResult, schema_for};

use crate::agent::tools::source_disclosure::{disclosure_status, runtime_detail};

pub(crate) struct SourceList;

#[derive(Deserialize, JsonSchema)]
struct SourceListArgs {}

#[async_trait]
impl Tool for SourceList {
    fn name(&self) -> &str {
        "source_list"
    }

    fn description(&self) -> &str {
        "List installed tool sources with their id, title, and status"
    }

    fn input_schema(&self) -> Value {
        schema_for::<SourceListArgs>()
    }

    fn prompt(&self) -> &str {
        "List installed sources before choosing a capability area.\n\
         Use source_get with the returned source id when you need operations, details, \
         or the reason an operation is unavailable."
    }

    fn summary(&self, _args: &Value, result: &ToolResult) -> String {
        if result.is_error() {
            "列出来源失败".into()
        } else {
            "列出来源".into()
        }
    }

    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> ToolResult {
        let sources = ctx
            .resources
            .sources
            .source_views()
            .into_iter()
            .filter(|source| ctx.resources.visible_sources.contains(source.id.as_str()))
            .collect::<Vec<_>>();
        if sources.is_empty() {
            return ToolResult::ok("No sources are installed.");
        }
        let mut out = String::new();
        for source in sources {
            let runtime_state =
                ctx.resources
                    .plugin_host
                    .state(&wem_protocol::plugin::PluginId::from_key(
                        source.id.as_str(),
                    ));
            out.push_str(&format!(
                "{} [{}; {}; {}] — {}\n",
                source.id,
                source.status.label(),
                format!("{runtime_state:?}").to_lowercase(),
                disclosure_status(ctx, source.id.as_str()).label(),
                source.title
            ));
            if let Some(detail) = source.detail {
                out.push_str(&format!("  {detail}\n"));
            }
            if let Some(detail) = runtime_detail(source.id.as_str()) {
                out.push_str(&format!("  {detail}\n"));
            }
        }
        ToolResult::ok(out.trim_end())
    }
}

pub(crate) fn register(reg: &crate::agent::tools::layer::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::source_id::SourceId::builtin("source-control"),
        std::sync::Arc::new(SourceList),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::Tool;

    #[tokio::test]
    async fn lists_installed_sources_with_their_status() {
        let ctx = crate::agent::tools::test_support::test_ctx(std::path::Path::new("."));
        let list = SourceList.execute(serde_json::json!({}), &ctx).await;
        assert!(!list.is_error(), "{}", list.content);
        assert!(
            list.content.contains("builtin:filesystem"),
            "{}",
            list.content
        );
        assert!(
            list.content
                .contains("builtin:web [NeedsConfig; stopped; opt-in]"),
            "{}",
            list.content
        );
    }
}
