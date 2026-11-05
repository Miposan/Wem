//! Tools — Agent 能力层
//!
//! 模块组织：
//! - interface — Tool + FsTool + ShellTool + ToolVerdict（工具声明面）
//! - context / result — ToolContext（调用环境）与 ToolResult（结果三态）
//! - registry — ToolRegistry（三入口注册 + 能力面分派 + 过滤 + 持久进程/文件追踪/store）
//! - danger — 危险命令识别器（shell 工具 verdict 的数据表）
//! - edit_guard — 编辑类工具共用的守卫（读过校验）与 diff 回显
//! - mcp — 外部工具来源（MCP server 连接 → 工具注入注册表）
//! - tool_surface — 工具面裁剪（角色 × 白名单）
//! - 各工具实现文件（file_ops / shell_ops / search_ops / knowledge_ops / ...）
//!
//!（agent 管理工具在会话域：sessions/agent_tools.rs）

pub mod danger;
pub mod context;
pub mod interface;
pub mod result;
pub mod mcp;
pub mod provider;
pub mod registry;
pub mod edit_guard;
pub mod file_tracker;
pub mod apply_patch;
pub mod file_ops;
pub mod shell_ops;
pub mod search_ops;
pub mod current_time;
pub mod task_ops;
pub mod ask_ops;
pub mod tool_surface;
pub mod knowledge_ops;
pub mod web_ops;

#[cfg(test)]
mod test_support;

pub use context::{AskSink, SnapshotSink, ToolContext, ToolEnv, ToolIdent, ToolResources};
pub use interface::{FsTool, ShellTool, Tool, ToolVerdict, parse_tool_args, schema_for};
pub use result::{Outcome, ToolResult, plain_summary, spill_content};
pub use provider::{ToolProvider, ToolProviderInfo};
pub use registry::{ToolEntry, ToolOrigin, ToolRegistry};
