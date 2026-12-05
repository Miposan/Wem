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
    /// 改名前的旧名（app_* → source_*）：模型可能照着旧会话里的写法调用
    fn aliases(&self) -> &'static [&'static str] {
        &["appget"]
    }

    fn name(&self) -> &str {
        "source_get"
    }

    fn description(&self) -> &str {
        "Get one source's status, detail, and operations"
    }

    fn input_schema(&self) -> Value {
        schema_for::<SourceGetArgs>()
    }

    fn prompt(&self) -> &str {
        "Inspect a source before using an unfamiliar capability area.\n\
         The response lists its operations and, when it is not ready, why. Listing an \
         operation does not grant permission or add it to the current request."
    }

    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let id = args
            .get("source_id")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        format!("查询来源 {id}")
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
            "{} — {} [{}; {}]\n{}\n",
            source.id,
            source.title,
            source.status.label(),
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
            out.push_str(&format!("- {} — {}\n", operation.name, operation.overview));
        }
        ToolResult::ok(out.trim_end())
    }
}

pub(crate) fn register(reg: &crate::agent::tools::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::tool_source::ToolSource::builtin("source-control"),
        std::sync::Arc::new(SourceGet),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gets_a_source_with_its_operations() {
        let ctx = crate::tests::test_ctx(std::path::Path::new("."));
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
        let ctx = crate::tests::test_ctx(std::path::Path::new("."));
        let got = SourceGet
            .execute(serde_json::json!({"source_id": "builtin:nope"}), &ctx)
            .await;
        assert!(got.is_error(), "{}", got.content);
        assert!(got.content.contains("不存在"), "{}", got.content);
    }
}
