//! 来源控制面：给 Agent 查询工具来源的状态与 operation 目录。
//!
//! 来源是工具的归组单位；模型仍调用具体 operation。这里的两个
//! operation 只读注册表派生出的 SourceView，不改变授权，也不等同于本次
//! 模型请求已经声明了列出的工具。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// 来源相对当前工具集的披露状态。
///
/// 四个状态都在回答同一个问题：为什么这个来源的 operation 不在本轮请求里，
/// 要让它出现得做什么。状态与随之要说的话长在同一个类型上——按标签字符串
/// 相等去分支，改一次文案提示就静默消失了
#[derive(Debug, Clone, Copy)]
enum DisclosureStatus {
    /// 核心来源：始终在工具集里
    Direct,
    /// 已启用，但 tool schema 预算满了，本轮被推迟
    Deferred,
    /// 已启用且本轮已声明
    Enabled,
    /// 未在本轮工具集中声明（用户没 opt-in）
    OptIn,
}

impl DisclosureStatus {
    /// 抬头里的短标签
    fn label(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Deferred => "deferred",
            Self::Enabled => "enabled",
            Self::OptIn => "opt-in",
        }
    }

    /// 这个状态下模型该做什么；None = 无需交代（已经能调，或本来就常在）
    fn hint(self) -> Option<&'static str> {
        match self {
            Self::OptIn => Some(
                "This source is not declared in the current tool set. Call source_set_enabled \
                 with this source id to expose its operations in the next step.",
            ),
            Self::Deferred => Some(
                "This source is enabled but the tool schema budget is full, so its \
                 operations were left out of the current declarations. Disable another \
                 optional source with source_set_enabled to free budget; this source's \
                 operations appear in the next step.",
            ),
            Self::Direct | Self::Enabled => None,
        }
    }
}

fn disclosure_status(ctx: &ToolContext, source_id: &str) -> DisclosureStatus {
    if crate::agent::tools::is_core_source(source_id) {
        DisclosureStatus::Direct
    } else if ctx.resources.deferred_sources.contains(source_id) {
        DisclosureStatus::Deferred
    } else if ctx.resources.active_sources.contains(source_id) {
        DisclosureStatus::Enabled
    } else {
        DisclosureStatus::OptIn
    }
}

fn runtime_detail(source_id: &str) -> Option<String> {
    (source_id == "builtin:shell").then(|| crate::agent::shell::current().runtime_detail())
}

pub struct SourceList;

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
                    .state(&wem_protocol::session::PluginId::from_key(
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

pub struct SourceGet;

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
                    .state(&wem_protocol::session::PluginId::from_key(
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

pub fn register_all(reg: &super::registry::ToolRegistry) {
    let source = super::SourceId::builtin("source-control");
    reg.register_in(source.clone(), std::sync::Arc::new(SourceList));
    reg.register_in(source, std::sync::Arc::new(SourceGet));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn source_control_lists_and_gets_installed_sources() {
        let ctx = super::super::test_support::test_ctx(std::path::Path::new("."));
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
        let ctx = super::super::test_support::test_ctx(std::path::Path::new("."));
        let got = SourceGet
            .execute(serde_json::json!({"source_id": "builtin:nope"}), &ctx)
            .await;
        assert!(got.is_error(), "{}", got.content);
        assert!(got.content.contains("不存在"), "{}", got.content);
    }
}
