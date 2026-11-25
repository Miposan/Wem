//! current_time — 当前时间工具（对标 Codex current_time）
//!
//! agent 处理任务时可能想知道当前时间（写日志、命名文件、判断时序）。
//! 极轻量、无参数、协议无关。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::layer::{Tool, ToolContext, ToolResult, schema_for};

pub(crate) struct CurrentTime;

/// 无参数工具：空参数结构（schemars 生成 {"type":"object"}，LLM 无需传参）
#[derive(Deserialize, JsonSchema)]
struct CurrentTimeArgs {}

#[async_trait]
impl Tool for CurrentTime {
    fn name(&self) -> &str {
        "current_time"
    }
    fn description(&self) -> &str {
        "Get the current date and time (for timestamps, log naming, or time-aware reasoning)"
    }
    fn input_schema(&self) -> serde_json::Value {
        schema_for::<CurrentTimeArgs>()
    }
    fn prompt(&self) -> &str {
        "Get the current date and time.\n\
         **When to use**: Naming files/logs with timestamps, or when time matters to the task.\n\
         Returns RFC 3339 local time with timezone offset (e.g. 2000-01-01T12:00:00+08:00) — \
         unambiguous, comparable with any other timestamp."
    }
    fn summary(&self, _args: &serde_json::Value, result: &ToolResult) -> String {
        format!("当前时间 {}", result.content)
    }
    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool {
        true
    }

    async fn execute(&self, _args: serde_json::Value, _ctx: &ToolContext) -> ToolResult {
        let now = chrono::Local::now();
        ToolResult::ok(now.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
    }
}

pub(crate) fn register(reg: &crate::agent::tools::layer::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::source_id::SourceId::builtin("system"),
        std::sync::Arc::new(CurrentTime),
    );
}
