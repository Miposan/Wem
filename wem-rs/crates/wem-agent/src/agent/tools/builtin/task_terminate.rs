//! task_terminate — 终止单个长任务，不影响同会话的其它任务。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::tools::{
    Tool, ToolContext, ToolContextCapabilities, ToolResult, parse_tool_args, schema_for,
};

pub(crate) fn register(reg: &crate::agent::tools::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::tool_source::ToolSource::builtin("tasks"),
        std::sync::Arc::new(TaskTerminate),
    );
}

pub(crate) struct TaskTerminate;

#[derive(Deserialize, JsonSchema)]
struct TaskTerminateArgs {
    /// Task handle from task_list: the id of a background command
    task_id: String,
}

#[async_trait]
impl Tool for TaskTerminate {
    fn name(&self) -> &str {
        "task_terminate"
    }
    fn description(&self) -> &str {
        "Terminate one long-running task (background command) by id — other tasks of the \
         session are not affected"
    }
    fn input_schema(&self) -> Value {
        schema_for::<TaskTerminateArgs>()
    }
    fn prompt(&self) -> &str {
        "Terminate one long-running task.\n\
         **When to use**: the task became irrelevant, is stuck, or its output shows \
         it went the wrong way. Only this task stops — sibling tasks keep running.\n\
         Sub agents are NOT tasks: steer them with send_to_sub_agent, free the slot with \
         release_agent."
    }

    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let id = args.get("task_id").and_then(|v| v.as_str()).unwrap_or("?");
        format!("终止单项任务 {id}")
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: TaskTerminateArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(e),
        };
        let Some(task) = ctx
            .tasks()
            .clone()
            .find_for_agent(&ctx.ident.agent_id, &a.task_id)
        else {
            return ToolResult::soft_error(format!(
                "任务 {} 不存在（已结束的任务无需终止）；用 task_list 查看仍在运行的任务",
                a.task_id
            ));
        };
        if task.status.is_terminal() {
            return ToolResult::ok(format!(
                "任务 {} 已结束（{}），无需终止",
                a.task_id,
                task.status.label()
            ));
        }
        // 统一停止：调登记行上创建者声明的停止入口（不按种类分派——
        // 后台命令=取消令牌、进程=终止摘除、子 agent=打断当前轮），
        // 终态由各自的收尾方落定
        let Some(stop) = &task.stop else {
            return ToolResult::soft_error(format!(
                "任务 {} 没有终止入口，只能等它自然结束（完成通知会送达）",
                a.task_id
            ));
        };
        if stop.stop().await {
            ToolResult::ok(format!("任务 {} 已请求停止。", a.task_id))
        } else {
            ToolResult::ok(format!("任务 {} 已结束。", a.task_id))
        }
    }
}
