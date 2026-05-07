//! Tools — Agent 能力层
//!
//! 定义 Tool trait 和 ToolRegistry 工具注册表。
//! 每个工具实现 Tool trait，提供名称、描述、JSON Schema、使用指南和执行逻辑。
//!
//! ## 已注册工具
//!
//! | 工具 | 说明 | 底层 |
//! |------|------|------|
//! | file_read / file_write / file_edit | 文件系统操作 | tokio::fs |
//! | shell_exec | Shell 命令执行 | tokio::process |
//! | doc_list / doc_get / doc_write / doc_search | Block System 文档操作 | block_system::service |
//! | todo_write / todo_read | 任务清单管理 | 内存 + SQLite |
//! | memory_get / memory_search / memory_write | Workspace 记忆操作 | block_system::service（/wem/ 路径） |
//!
//! ## ToolRegistry
//!
//! 工具注册表管理所有工具实例。它负责：
//! - 按 allowed_tools 列表过滤工具（用于限制 Agent 可用工具范围）
//! - 生成 ToolDef（发给 LLM 的工具定义 JSON Schema）
//! - 生成工具使用指南（注入 system prompt）

pub mod file_ops;
pub mod shell_ops;
pub mod doc_ops;
pub mod todo_ops;
pub mod memory_ops;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::provider::ToolDef;
use crate::repo::Db;
use todo_ops::TodoStore;

/// 工具执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: String,     // 结果文本或错误信息
    pub is_error: bool,      // true 表示执行出错
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: false }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: true }
    }
}

/// 工具执行的上下文，每次调用时由 AgentLoop 传入
pub struct ToolContext {
    pub working_dir: PathBuf,   // 当前工作目录（文件操作的基础路径）
    pub session_id: String,     // 当前会话 ID（用于 todo 等按会话隔离的工具）
    pub db: Option<Db>,         // 数据库实例（用于 doc/memory 等需要数据库的工具）
}

/// 工具 trait — 所有 Agent 工具必须实现此接口
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;                          // 工具名称（LLM 调用时使用）
    fn description(&self) -> &str;                   // 工具描述（LLM 选择工具时参考）
    fn input_schema(&self) -> serde_json::Value;     // 输入参数的 JSON Schema
    fn prompt(&self) -> &str;                        // 使用指南（注入 system prompt）

    /// 执行工具调用，返回结果
    async fn execute(
        &self,
        args: serde_json::Value,                     // LLM 传入的参数
        ctx: &ToolContext,                           // 执行上下文
    ) -> ToolResult;
}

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
        reg.register(Arc::new(doc_ops::DocWrite));
        reg.register(Arc::new(doc_ops::DocSearch));
        reg.register(Arc::new(todo_ops::TodoWrite { store: todo_store.clone() }));
        reg.register(Arc::new(todo_ops::TodoRead { store: todo_store }));
        reg.register(Arc::new(memory_ops::MemoryGet));
        reg.register(Arc::new(memory_ops::MemorySearch));
        reg.register(Arc::new(memory_ops::MemoryWrite));
        reg
    }

    pub fn todo_store(&self) -> TodoStore {
        self.todo_store.clone()
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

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
