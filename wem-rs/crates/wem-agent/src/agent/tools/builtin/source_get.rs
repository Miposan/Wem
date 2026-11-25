//! source_get — 看一个来源的说明与 operation 目录。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

use crate::agent::tools::source_disclosure::{disclosure_status, runtime_detail};

pub(crate) struct SourceGet;

#[derive(Deserialize, JsonSchema)]
struct SourceGetArgs {
    /// Source id returned by source_list, for example builtin:filesystem
    source_id: String,
}

#[async_trait]
impl Tool for SourceGet {
    fn name(&self) -> &str {
        "source_get"
    }

    fn description(&self) -> &str {
        "Get one source's status, detail, and available operations"
    }

    fn input_schema(&self) -> Value {
        schema_for::<SourceGetArgs>()
    }

    fn prompt(&self) -> &str {
        "Inspect an source before using an unfamiliar capability area.\n\
         The response lists operations and explains unavailable ones. Listing an \
         operation does not grant permission or add it to the current request."
    }

    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let id = args
            .get("source_id")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        format!("查询来源 {id}")
    }

    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: SourceGetArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(e),
        };
        let sources = ctx
            .resources
            .sources
            .source_views()
            .into_iter()
            .filter(|source| ctx.resources.visible_sources.contains(source.id.as_str()))
            .collect::<Vec<_>>();
        let Some(source) = sources
            .iter()
            .find(|source| source.id.as_str() == a.source_id)
        else {
            return ToolResult::soft_error(format!(
                "来源 {} 不存在；先用 source_list 查询可用来源",
                a.source_id
            ));
        };
        // 状态算一次：抬头里的标签与随后的下一步提示出自同一个判据
        let disclosure = disclosure_status(ctx, source.id.as_str());
        let mut out = format!(
            "{} — {} [{}; {}; {}]\n{}\n",
            source.id,
            source.title,
            source.status.label(),
            format!(
                "{:?}",
                ctx.resources
                    .plugin_host
                    .state(&wem_protocol::plugin::PluginId::from_key(
                        source.id.as_str()
                    ))
            )
            .to_lowercase(),
            disclosure.label(),
            source.overview
        );
        if let Some(hint) = disclosure.hint() {
            out.push_str(hint);
            out.push('\n');
        }
        if let Some(detail) = &source.detail {
            out.push_str(&format!("Detail: {detail}\n"));
        }
        if let Some(detail) = runtime_detail(source.id.as_str()) {
            out.push_str(&format!("Detail: {detail}\n"));
        }
        out.push_str("Operations:\n");
        for operation in &source.operations {
            let state = if operation.available {
                "available"
            } else {
                "unavailable"
            };
            out.push_str(&format!(
                "- {} [{state}] — {}\n",
                operation.name, operation.overview
            ));
            if let Some(reason) = &operation.unavailable_reason {
                out.push_str(&format!("  Reason: {reason}\n"));
            }
        }
        ToolResult::ok(out.trim_end())
    }
}

pub(crate) fn register(reg: &crate::agent::tools::layer::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::source_id::SourceId::builtin("source-control"),
        std::sync::Arc::new(SourceGet),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gets_a_source_with_its_operations() {
        let ctx = crate::agent::tools::test_support::test_ctx(std::path::Path::new("."));
        let get = SourceGet
            .execute(serde_json::json!({"source_id": "builtin:filesystem"}), &ctx)
            .await;
        assert!(!get.is_error(), "{}", get.content);
        assert!(get.content.contains("read_file"), "{}", get.content);
        assert!(get.content.contains("apply_patch"), "{}", get.content);

        let shell = SourceGet
            .execute(serde_json::json!({"source_id": "builtin:shell"}), &ctx)
            .await;
        let expected_backend = if cfg!(target_os = "windows") {
            "PowerShell"
        } else {
            "sh"
        };
        assert!(
            shell
                .content
                .contains(&format!("Backend: {expected_backend}")),
            "{}",
            shell.content
        );
    }

    #[tokio::test]
    async fn source_get_rejects_unknown_source() {
        let ctx = crate::agent::tools::test_support::test_ctx(std::path::Path::new("."));
        let got = SourceGet
            .execute(serde_json::json!({"source_id": "builtin:nope"}), &ctx)
            .await;
        assert!(got.is_error(), "{}", got.content);
        assert!(got.content.contains("不存在"), "{}", got.content);
    }
}
