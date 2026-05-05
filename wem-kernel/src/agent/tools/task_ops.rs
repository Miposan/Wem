//! Task Tools — Agent 操作任务系统的工具
//!
//! task_list:    列出所有任务
//! task_get:     读取任务上下文（markdown）
//! task_create:  创建新任务
//! task_complete: 标记任务完成

use async_trait::async_trait;
use serde::Deserialize;

use super::{Tool, ToolContext, ToolResult};
use crate::agent::task_context::ContextLoader;
use crate::block_system::service::wem;

// ─── TaskList ──────────────────────────────────────────────────

pub struct TaskList;

#[async_trait]
impl Tool for TaskList {
    fn name(&self) -> &str { "task_list" }
    fn description(&self) -> &str { "List all tasks in the workspace" }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    fn prompt(&self) -> &str {
        "List all tasks in the workspace.\n\
         Returns each task's ID and title."
    }

    async fn execute(&self, _args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let _ = ContextLoader::ensure_workspace(db);

        match ContextLoader::list_tasks(db) {
            Ok(tasks) => {
                if tasks.is_empty() {
                    return ToolResult::ok("No tasks.");
                }
                let lines: Vec<String> = tasks.iter()
                    .map(|t| t.to_router_line())
                    .collect();
                ToolResult::ok(lines.join("\n"))
            }
            Err(e) => ToolResult::error(format!("Failed to list tasks: {}", e)),
        }
    }
}

// ─── TaskGet ───────────────────────────────────────────────────

pub struct TaskGet;

#[derive(Deserialize)]
struct TaskGetArgs {
    task_id: String,
}

#[async_trait]
impl Tool for TaskGet {
    fn name(&self) -> &str { "task_get" }
    fn description(&self) -> &str { "Read a task's full context as Markdown" }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "The task ID (from task_list)"
                }
            },
            "required": ["task_id"]
        })
    }
    fn prompt(&self) -> &str {
        "Read a task's full context from the workspace.\n\
         Returns the task content in Markdown format, including metadata, context, and history.\n\
         Use this before resuming work on a task to understand its current state."
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: TaskGetArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        match ContextLoader::load_task(db, &args.task_id) {
            Ok(task) => {
                if task.content_md.is_empty() {
                    ToolResult::ok(format!("Task: {}\n(Empty task)", task.title))
                } else {
                    ToolResult::ok(task.content_md)
                }
            }
            Err(e) => ToolResult::error(format!("Failed to load task: {}", e)),
        }
    }
}

// ─── TaskCreate ────────────────────────────────────────────────

pub struct TaskCreate;

#[derive(Deserialize)]
struct TaskCreateArgs {
    title: String,
}

#[async_trait]
impl Tool for TaskCreate {
    fn name(&self) -> &str { "task_create" }
    fn description(&self) -> &str { "Create a new task in the workspace" }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Task title"
                }
            },
            "required": ["title"]
        })
    }
    fn prompt(&self) -> &str {
        "Create a new task in the workspace.\n\
         Use this when starting new work that needs tracking.\n\
         The task will be stored under /wem/tasks/ and can be resumed later."
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: TaskCreateArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        let _ = ContextLoader::ensure_workspace(db);

        match ContextLoader::create_task(db, &args.title) {
            Ok(task) => ToolResult::ok(format!(
                "Task created: {} (id: {})",
                task.title, task.id
            )),
            Err(e) => ToolResult::error(format!("Failed to create task: {}", e)),
        }
    }
}

// ─── TaskComplete ──────────────────────────────────────────────

pub struct TaskComplete;

#[derive(Deserialize)]
struct TaskCompleteArgs {
    task_id: String,
}

#[async_trait]
impl Tool for TaskComplete {
    fn name(&self) -> &str { "task_complete" }
    fn description(&self) -> &str { "Mark a task as completed" }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "The task ID to complete"
                }
            },
            "required": ["task_id"]
        })
    }
    fn prompt(&self) -> &str {
        "Mark a task as completed. Use this when all work on a task is done.\n\
         Automatically triggered when all todo steps are completed."
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: TaskCompleteArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        match wem::set_task_status(db, &args.task_id, wem::STATUS_COMPLETED) {
            Ok(()) => ToolResult::ok(format!("Task {} completed", &args.task_id[..8.min(args.task_id.len())])),
            Err(e) => ToolResult::error(format!("Failed to complete task: {}", e)),
        }
    }
}
