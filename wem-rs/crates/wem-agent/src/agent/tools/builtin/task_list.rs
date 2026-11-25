//! task_list — 列本 agent 仍在跑或待机的长任务。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

pub(crate) fn register(reg: &crate::agent::tools::layer::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::source_id::SourceId::builtin("tasks"),
        std::sync::Arc::new(TaskList),
    );
}

pub(crate) struct TaskList;

#[derive(Deserialize, JsonSchema)]
struct TaskListArgs {
    /// Optional source id from source_list, for example builtin:shell
    #[serde(default)]
    source_id: Option<String>,
}

#[async_trait]
impl Tool for TaskList {
    fn name(&self) -> &str {
        "task_list"
    }
    fn description(&self) -> &str {
        "List this agent's running commands, optionally filtered by source id"
    }
    fn input_schema(&self) -> Value {
        schema_for::<TaskListArgs>()
    }
    fn prompt(&self) -> &str {
        "List the active long-running tasks of this session.\n\
         **When to use**: after starting a background command (shell_exec run_in_background). \
         Finished tasks are omitted; their completion message still contains the task id, \
         and task_output can read that id directly.\n\
         Pass source_id to inspect tasks owned by one source. Progress is shown when available.\n\
         Do not call this in a loop to watch status — roster pushes and completion notices \
         update on their own.\n\
         Use task_output to read a task's output; task_terminate to stop one."
    }

    fn summary(&self, _args: &Value, _result: &ToolResult) -> String {
        "列出长任务".into()
    }

    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: TaskListArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(e),
        };
        let tasks = ctx
            .resources
            .tasks
            .clone()
            .list_active_for_agent(&ctx.ident.agent_id)
            .into_iter()
            .filter(|task| {
                a.source_id.as_deref().is_none_or(|source_id| {
                    task.kind
                        .source()
                        .is_some_and(|task_source| task_source.as_str() == source_id)
                })
            })
            .collect::<Vec<_>>();
        if tasks.is_empty() {
            return ToolResult::ok("No long-running tasks.");
        }
        let mut out = String::new();
        for t in tasks {
            out.push_str(&format!(
                "[{}] {} — {} (started {}){}\n",
                t.kind.display_name(),
                t.id,
                t.status.label(),
                t.started_at,
                summary_head(&t.summary),
            ));
        }
        ToolResult::ok(out.trim_end().to_string())
    }
}

fn summary_head(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else {
        let cut = s.floor_char_boundary(s.len().min(80));
        format!("：{}", &s[..cut])
    }
}
