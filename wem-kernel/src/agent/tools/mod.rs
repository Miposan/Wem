//! Tools — Agent 能力层
//!
//! 定义 Tool trait 和 ToolRegistry 工具注册表。
//! 每个工具实现 Tool trait，提供名称、描述、JSON Schema、使用指南和执行逻辑。
//!
//! ## 已注册工具
//!
//! | 工具 | 说明 | 底层 | 权限语义 |
//! |------|------|------|----------|
//! | file_read / file_write / file_edit | 文件系统操作 | tokio::fs | target_path + is_write |
//! | shell_exec | Shell 命令执行 | tokio::process | target_command |
//! | doc_list / doc_get / doc_write / doc_search | Block System 文档操作 | block_system::service | tool-wide |
//! | memory_get / memory_search / memory_write | Workspace 记忆操作 | block_system::service（/wem/ 路径） | tool-wide |
//!
//! ## 权限钩子
//!
//! Tool trait 提供四个权限相关方法（带默认实现），供 `PermissionEngine::check` 提取：
//! - `target_path` — 文件类工具返回操作路径（触发危险路径检查 + 路径规则匹配）
//! - `target_command` — shell 类工具返回命令（触发命令规则匹配）
//! - `is_write` — 是否写操作（决定 acceptEdits 是否自动批准）
//! - `check_permissions` — 工具自身的内容级检查（如 Bash 命令分类，P1 实现）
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
pub mod memory_ops;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::permission::Decision;
use crate::agent::provider::ToolDef;
use crate::repo::Db;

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
    pub session_id: String,     // 当前会话 ID
    pub db: Option<Db>,         // 数据库实例（用于 doc/memory 等需要数据库的工具）
}

/// 工具 trait — 所有 Agent 工具必须实现此接口
///
/// 权限相关方法（`target_path` / `target_command` / `is_write` / `check_permissions`）
/// 均带默认实现，不破坏现有工具；文件类与 shell 类工具按需 override。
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

    // ── 权限钩子（带默认实现）──────────────────────────────────

    /// 工具操作的目标路径（file_read/write/edit 返回，其余 None）
    ///
    /// 触发危险路径检查（bypass-immune）+ 路径规则匹配（globset）
    fn target_path(&self, _args: &serde_json::Value) -> Option<PathBuf> {
        None
    }

    /// 工具执行的命令（shell_exec 返回，其余 None）
    ///
    /// 触发命令规则匹配（前缀 `:*` 或精确）
    fn target_command(&self, _args: &serde_json::Value) -> Option<String> {
        None
    }

    /// 是否写操作（决定 acceptEdits 模式是否在工作区内自动批准）
    ///
    /// file_write/file_edit = true；file_read/shell_exec = false
    /// （acceptEdits 只自动批准文件编辑，Bash 始终单独判定）
    fn is_write(&self) -> bool {
        false
    }

    /// 工具自身的内容级权限检查（如 Bash 命令分类、注入检测）
    ///
    /// 返回 `None` = passthrough（交由引擎按规则/路径/模式判定）。
    /// 返回 `Some(Ask/Deny)` 会穿透 bypass（bypass-immune）。
    /// P1 阶段由 shell_exec 实现命令分类。
    fn check_permissions(&self, _args: &serde_json::Value) -> Option<Decision> {
        None
    }
}

pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        let mut reg = Self {
            tools: HashMap::new(),
        };
        reg.register(Arc::new(file_ops::FileRead));
        reg.register(Arc::new(file_ops::FileWrite));
        reg.register(Arc::new(file_ops::FileEdit));
        reg.register(Arc::new(shell_ops::ShellExec));
        reg.register(Arc::new(doc_ops::DocList));
        reg.register(Arc::new(doc_ops::DocGet));
        reg.register(Arc::new(doc_ops::DocWrite));
        reg.register(Arc::new(doc_ops::DocSearch));
        reg.register(Arc::new(memory_ops::MemoryGet));
        reg.register(Arc::new(memory_ops::MemorySearch));
        reg.register(Arc::new(memory_ops::MemoryWrite));
        reg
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
