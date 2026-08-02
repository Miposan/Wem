//! get_context_remaining — 上下文剩余查询工具（对标 Codex `get_context_remaining`）
//!
//! agent 在长任务中自查上下文用量，避免超限前措手不及（超限会被迫压缩，丢失细节）。
//! 输出复用 [`ContextFragment`] 系统：渲染成 `<wem_context source="token_budget">` 自描述块，
//! 与 IDE 上下文等其它来源一致、可裁剪（对标 Codex `TokenBudgetRemainingContext`）。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolCategory, ToolContext, ToolResult, schema_for};

pub struct GetContextRemaining;

#[derive(Deserialize, JsonSchema)]
struct GetContextRemainingArgs {
    /// 无参数；查询当前会话上下文用量
    #[serde(default)]
    _unused: Option<serde_json::Value>,
}

#[async_trait]
impl Tool for GetContextRemaining {
    fn name(&self) -> &str { "get_context_remaining" }
    fn description(&self) -> &str {
        "Check how much context (tokens) remains in the current session before compression kicks in"
    }
    fn input_schema(&self) -> serde_json::Value { schema_for::<GetContextRemainingArgs>() }
    fn prompt(&self) -> &str {
        "Check remaining context budget.\n\
         **When to use**: Before starting a large task, or after long conversations,\n\
         to gauge whether you have room to continue or should wrap up early.\n\
         Returns current usage / max (in tokens). No arguments needed."
    }
    fn category(&self) -> ToolCategory { ToolCategory::AgentControl }
    fn is_read_only(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, _args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let max = ctx.context_max;
        let used = ctx.context_used;
        if max == 0 {
            return ToolResult::ok("Context budget unknown (no max configured).");
        }
        let remaining = max.saturating_sub(used);
        let pct = used * 100 / max;
        // 渲染成 token_budget 来源的上下文片段（与其它 ContextFragment 一致）
        let body = format!("tokens used: {used}, max: {max}, remaining: {remaining} ({pct}% used)");
        let fragment = crate::agent::context_fragment::ContextFragment::render(
            &crate::agent::context_fragment::SimpleFragment::new("token_budget", body),
        );
        ToolResult::ok(fragment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_token_budget_fragment() {
        // 直接测输出逻辑（不依赖 ToolContext，用字段模拟）
        let used = 50_000u32;
        let max = 200_000u32;
        let remaining = max.saturating_sub(used);
        let pct = used * 100 / max;
        let body = format!("tokens used: {used}, max: {max}, remaining: {remaining} ({pct}% used)");
        let fragment = crate::agent::context_fragment::ContextFragment::render(
            &crate::agent::context_fragment::SimpleFragment::new("token_budget", body),
        );
        assert!(fragment.contains("<wem_context source=\"token_budget\">"));
        assert!(fragment.contains("remaining: 150000"));
        assert!(fragment.contains("25% used"));
        assert!(fragment.contains("</wem_context>"));
    }
}
