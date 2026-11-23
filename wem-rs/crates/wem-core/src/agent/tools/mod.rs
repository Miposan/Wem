//! Tools — Agent 能力层
//!
//! 模块组织：
//! - interface — Tool + FsTool + ShellTool（工具声明面）
//! - args — 模型给的参数串：鲁棒解析（修双编码/尾巴脏/空参）+ 正确用法提示
//! - context / result — ToolContext（调用环境）与 ToolResult（结果三态）
//! - registry — ToolRegistry（工具安装、来源与执行形态）
//! - edit_guard — 编辑类工具共用的守卫（读过校验）与 diff 回显
//! - mcp — 外部工具来源（MCP server 连接 → 工具注入注册表）
//! - tool_surface — 从工具箱解析某个 Agent 在当前 Step 的可用工具
//! - 各工具实现文件（file_ops / shell_ops / search_ops / ...）
//!
//!（agent 管理工具在会话域：sessions/agent_tools.rs）

pub mod apply_patch;
pub(crate) mod args;
pub mod ask_ops;
pub mod context;
pub mod current_time;
pub mod edit_guard;
pub mod file_ops;
pub mod file_tracker;
pub mod history_ops;
pub mod interface;
pub mod mcp;
pub mod provider;
pub mod registry;
pub mod result;
pub mod search_ops;
pub mod shell_ops;
pub mod source_ops;
pub mod spec;
pub mod task_ops;
pub mod timer;
pub mod tool_surface;
pub mod web_ops;

#[cfg(test)]
mod test_support;

pub use context::{
    AskSink, HistoryQuery, HistoryQuerySource, HistoryRecord, HistorySearchHit, SnapshotSink,
    SourceViewSource, ToolContext, ToolEnv, ToolIdent, ToolResources,
};
pub use interface::{FsTool, ShellTool, Tool, parse_tool_args, schema_for};
pub use provider::{ToolProvider, ToolProviderInfo};
pub use registry::{ToolEntry, ToolHandler, ToolOrigin, ToolRegistry};
pub use result::{Outcome, ToolResult, plain_summary};
pub use spec::{SourceId, SourceStatus, SourceView, ToolOperationView, ToolSpec};
pub use tool_surface::{AgentToolSet, ToolRole, is_core_source};
