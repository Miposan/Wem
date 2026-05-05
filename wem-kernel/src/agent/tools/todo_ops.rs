//! TodoOps — 任务管理工具（Claude Code 风格）
//!
//! Agent 通过 `todo_write` 维护当前 task 的子步骤清单。
//! 数据按 session_id 隔离，持久化在 agent_sessions.todos 列（JSON）。

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::{Tool, ToolContext, ToolResult};
use crate::repo::lock_db;

// ─── 数据模型 ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub text: String,
    pub status: TodoStatus,
}

/// 共享任务存储：按 session_id 隔离。
pub type TodoStore = Arc<std::sync::Mutex<HashMap<String, Vec<TodoItem>>>>;

pub fn new_todo_store() -> TodoStore {
    Arc::new(std::sync::Mutex::new(HashMap::new()))
}

// ─── 持久化辅助 ────────────────────────────────────────────

fn save_to_db(db: &crate::repo::Db, session_id: &str, items: &[TodoItem]) {
    let conn = lock_db(db);
    let json = serde_json::to_string(items).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "UPDATE agent_sessions SET todos = ?2 WHERE id = ?1",
        rusqlite::params![session_id, json],
    ).ok();
}

pub fn load_from_db(db: &crate::repo::Db, session_id: &str) -> Vec<TodoItem> {
    let conn = lock_db(db);
    let mut stmt = match conn.prepare("SELECT todos FROM agent_sessions WHERE id = ?1") {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let json: String = match stmt.query_row(rusqlite::params![session_id], |row| row.get(0)) {
        Ok(j) => j,
        Err(_) => return Vec::new(),
    };
    serde_json::from_str(&json).unwrap_or_default()
}

// ─── TodoWrite ─────────────────────────────────────────────
//
// 单一写入接口：传入完整任务列表，整体替换。

pub struct TodoWrite {
    pub store: TodoStore,
}

#[derive(Deserialize)]
struct TodoWriteArgs {
    todos: Vec<TodoWriteItem>,
}

#[derive(Deserialize)]
struct TodoWriteItem {
    text: String,
    status: TodoStatus,
}

#[async_trait]
impl Tool for TodoWrite {
    fn name(&self) -> &str { "todo_write" }

    fn description(&self) -> &str { "Create or update the task checklist" }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "text": { "type": "string", "description": "Step description" },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "completed"],
                                "description": "Step status"
                            }
                        },
                        "required": ["text", "status"]
                    },
                    "description": "Complete step list (replaces all existing steps)"
                }
            },
            "required": ["todos"]
        })
    }

    fn prompt(&self) -> &str {
        "Create or update the step checklist for the current task. \
         Pass the COMPLETE list of steps — this replaces all existing steps. \
         Use this to:\n\
         - Plan steps at the start of a task\n\
         - Mark steps as in_progress when starting them\n\
         - Mark steps as completed when done\n\
         - Add new steps discovered during work\n\
         Keep descriptions concise."
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: TodoWriteArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };

        let items: Vec<TodoItem> = args
            .todos
            .into_iter()
            .enumerate()
            .map(|(i, item)| TodoItem {
                id: format!("T{}", i + 1),
                text: item.text,
                status: item.status,
            })
            .collect();
        let count = items.len();

        // 持久化
        if let Some(db) = &ctx.db {
            save_to_db(db, &ctx.session_id, &items);
        }

        // 更新内存
        let mut store = self.store.lock().unwrap();
        store.insert(ctx.session_id.to_string(), items);

        ToolResult::ok(format!("Todo list updated: {} steps", count))
    }
}

// ─── TodoRead ──────────────────────────────────────────────

pub struct TodoRead {
    pub store: TodoStore,
}

#[async_trait]
impl Tool for TodoRead {
    fn name(&self) -> &str { "todo_read" }

    fn description(&self) -> &str { "Read current task checklist" }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }

    fn prompt(&self) -> &str {
        "Read the current task checklist. Returns all steps with their statuses."
    }

    async fn execute(&self, _args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let store = self.store.lock().unwrap();
        let items = store.get(&ctx.session_id);
        let Some(items) = items else {
            return ToolResult::ok("No steps.");
        };
        if items.is_empty() {
            return ToolResult::ok("No steps.");
        }
        let lines: Vec<String> = items
            .iter()
            .map(|t| {
                let mark = match t.status {
                    TodoStatus::Pending => "☐",
                    TodoStatus::InProgress => "►",
                    TodoStatus::Completed => "☑",
                };
                format!("{} [{}] {}", mark, t.id, t.text)
            })
            .collect();
        ToolResult::ok(lines.join("\n"))
    }
}
