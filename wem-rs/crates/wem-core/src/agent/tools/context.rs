//! ToolContext + ToolResult + ToolCategory — 工具执行上下文与分类

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::exec::ExecManager;
use crate::agent::permission::Decision;
use crate::agent::session::AgentEvent;

/// 工具执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: String,
    pub is_error: bool,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: false }
    }
    pub fn error(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: true }
    }
}

/// 工具执行的上下文，每次调用时由 AgentLoop 传入。
pub struct ToolContext {
    pub working_dir: PathBuf,
    pub session_id: String,
    pub cancel: tokio_util::sync::CancellationToken,
    pub progress: tokio::sync::broadcast::Sender<AgentEvent>,
    pub exec: Arc<ExecManager>,
    pub file_tracker: Arc<super::file_tracker::FileReadTracker>,
    pub context_used: u32,
    pub context_max: u32,
    pub store: Option<Arc<crate::knowledge::storage::SqliteStore>>,
}

/// 工具分类 — 权限分组 / 子 agent 白名单 / 未来 ToolSearch 共用
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCategory {
    Filesystem,
    Shell,
    Knowledge,
    Web,
    AgentControl,
    Mcp,
}

impl ToolCategory {
    pub fn default_read_only(self) -> bool {
        matches!(self, ToolCategory::Web)
    }
}

// ─── schema 生成 helper ────────────────────────────────────

/// 从 `#[derive(JsonSchema)]` 的 Args struct 自动生成 input_schema
pub fn schema_for<T: schemars::JsonSchema>() -> serde_json::Value {
    let generator = schemars::r#gen::SchemaGenerator::default();
    let root = generator.into_root_schema_for::<T>();
    serde_json::to_value(&root.schema).unwrap_or_else(|_| serde_json::json!({"type": "object"}))
}

// ─── Tool trait ────────────────────────────────────────────

/// 所有 Agent 工具必须实现此接口
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> serde_json::Value;
    fn prompt(&self) -> &str { "" }
    fn category(&self) -> ToolCategory;

    fn is_read_only(&self, _args: &serde_json::Value) -> bool {
        self.category().default_read_only()
    }
    fn is_destructive(&self, _args: &serde_json::Value) -> bool { false }
    fn is_concurrency_safe(&self, args: &serde_json::Value) -> bool {
        self.is_read_only(args)
    }
    fn validate_input(&self, _args: &serde_json::Value) -> Result<(), String> { Ok(()) }
    fn max_result_chars(&self) -> usize { 40_000 }
    fn path_target(&self, _args: &serde_json::Value) -> Option<PathBuf> { None }
    fn command_target(&self, _args: &serde_json::Value) -> Option<String> { None }
    fn check_permissions(&self, _args: &serde_json::Value) -> Option<Decision> { None }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult;
}
