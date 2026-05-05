//! Tools — Agent 能力层
//!
//! 定义 Tool trait、ToolRegistry、ToolContext，
//! 以及各工具实现。

pub mod file_ops;
pub mod shell_ops;
pub mod doc_ops;
pub mod todo_ops;
pub mod task_ops;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::provider::ToolDef;
use crate::repo::Db;
use todo_ops::TodoStore;

// ─── 工具执行结果 ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: String,
    pub is_error: bool,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
        }
    }
}

// ─── 工具执行上下文 ────────────────────────────────────────────

pub struct ToolContext {
    pub working_dir: PathBuf,
    pub session_id: String,
    pub db: Option<Db>,
}

// ─── Tool trait ────────────────────────────────────────────────

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> serde_json::Value;
    fn prompt(&self) -> &str;

    async fn execute(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> ToolResult;
}

// ─── ToolRegistry ──────────────────────────────────────────────

pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
    todo_store: TodoStore,
}

impl ToolRegistry {
    pub fn new() -> Self {
        let todo_store = todo_ops::new_todo_store();
        let mut reg = Self {
            tools: HashMap::new(),
            todo_store: todo_store.clone(),
        };
        reg.register(Arc::new(file_ops::FileRead));
        reg.register(Arc::new(file_ops::FileWrite));
        reg.register(Arc::new(file_ops::FileEdit));
        reg.register(Arc::new(shell_ops::ShellExec));
        reg.register(Arc::new(doc_ops::DocList));
        reg.register(Arc::new(doc_ops::DocGet));
        reg.register(Arc::new(doc_ops::DocSearch));
        reg.register(Arc::new(todo_ops::TodoWrite { store: todo_store.clone() }));
        reg.register(Arc::new(todo_ops::TodoRead { store: todo_store }));
        reg.register(Arc::new(task_ops::TaskList));
        reg.register(Arc::new(task_ops::TaskGet));
        reg.register(Arc::new(task_ops::TaskCreate));
        reg.register(Arc::new(task_ops::TaskComplete));
        reg
    }

    pub fn todo_store(&self) -> TodoStore {
        self.todo_store.clone()
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    /// 按 name 获取工具的 Arc 引用，可安全跨并行任务共享。
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn tool_defs(&self, allowed: &[String]) -> Vec<ToolDef> {
        self.filtered_tools(allowed)
            .into_iter()
            .map(|(_, tool)| ToolDef {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                input_schema: tool.input_schema(),
            })
            .collect()
    }

    pub fn tool_prompts(&self, allowed: &[String]) -> Vec<(&str, &str)> {
        self.filtered_tools(allowed)
            .into_iter()
            .map(|(_, tool)| (tool.name(), tool.prompt()))
            .collect()
    }

    fn filtered_tools(&self, allowed: &[String]) -> Vec<(&String, &Arc<dyn Tool>)> {
        let allowed_set: HashSet<&str> = allowed.iter().map(String::as_str).collect();
        let mut entries: Vec<_> = self
            .tools
            .iter()
            .filter(|(name, _)| allowed_set.is_empty() || allowed_set.contains(name.as_str()))
            .collect();
        entries.sort_unstable_by(|(name_a, _), (name_b, _)| name_a.cmp(name_b));
        entries
    }

    pub fn all_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.keys().cloned().collect();
        names.sort_unstable();
        names
    }
}
