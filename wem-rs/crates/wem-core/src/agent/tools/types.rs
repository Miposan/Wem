//! ToolContext + ToolResult + ToolCategory — 工具执行上下文与分类

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::exec::ExecManager;
use wem_protocol::event::AgentEvent;
use wem_protocol::permission::Decision;

/// 工具执行结果（工具视角：文字输出 + 附带图片路径）
///
/// content 是给模型看的文字；images 是产出的图片文件路径（file_read 读图片、
/// 截图类工具）。executor 组装成协议层 ContentBlock::ToolResult 时，文字成
/// Text 子块、图片成 Image 子块。图片不走 40k 字符截断——大小防线在产出侧
/// （file_read 限 5MB）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: String,
    /// 附带图片的本地路径（空 = 纯文字结果，绝大多数工具）
    #[serde(default)]
    pub images: Vec<String>,
    pub is_error: bool,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), images: Vec::new(), is_error: false }
    }
    pub fn error(content: impl Into<String>) -> Self {
        Self { content: content.into(), images: Vec::new(), is_error: true }
    }
    /// 文字 + 图片的成功结果（图片路径相对/绝对均可，投影时按绝对路径读）
    pub fn ok_with_images(content: impl Into<String>, images: Vec<String>) -> Self {
        Self { content: content.into(), images, is_error: false }
    }
}

/// 工具执行的上下文，每次调用时由 AgentLoop 传入。
pub struct ToolContext {
    pub working_dir: PathBuf,
    /// 会话 ID（工具结果回写定位）
    pub session_id: String,
    pub cancel: tokio_util::sync::CancellationToken,
    pub progress: tokio::sync::broadcast::Sender<AgentEvent>,
    pub exec: Arc<ExecManager>,
    /// 后台任务管理（shell_exec 的 run_in_background 用）
    pub background: Arc<crate::agent::exec::BackgroundTaskManager>,
    pub file_tracker: Arc<super::file_tracker::FileReadTracker>,
    pub context_used: u32,
    pub context_max: u32,
    pub store: Option<Arc<crate::knowledge::storage::SqliteStore>>,
    /// 执行者的 agent id（主 agent = "main"；report_to_parent 判断自己是谁用）
    pub agent_id: String,
    /// agent 管理回调（SessionControl 实现；工具域只认这个面，None = 测试态不可用）
    pub agent_control: Option<Arc<dyn super::agent_ops::AgentControl>>,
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

/// 从 #[derive(JsonSchema)] 的 Args struct 自动生成 input_schema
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
