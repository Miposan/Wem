//! Tools — Agent 能力层
//!
//! 模块组织：
//! - types — Tool + FsTool + ShellTool + ToolVerdict + ToolContext/ToolResult（共享类型）
//! - registry — ToolRegistry（三入口注册 + 能力面分派 + 过滤 + 持久进程/文件追踪/store）
//! - danger — 危险命令识别器（shell 工具 verdict 的数据表）
//! - agent_ops — agent 管理（spawn/list/log/cancel/通信；AgentControl 回调注入）
//! - mcp — 外部工具来源（MCP server 连接 → 工具注入注册表）
//! - 各工具实现文件（file_ops / shell_ops / search_ops / exec_ops / knowledge_ops / ...）

pub mod danger;
pub mod context;
pub mod interface;
pub mod result;
pub mod mcp;
pub mod registry;
pub mod exec_ops;
pub mod file_tracker;
pub mod apply_patch;
pub mod file_ops;
pub mod shell_ops;
pub mod search_ops;
pub mod current_time;
pub mod task_ops;
pub mod tool_surface;
pub mod knowledge_ops;
pub mod web_ops;

pub use context::{ToolContext, ToolEnv, ToolIdent, ToolResources};
pub use interface::{FsTool, ShellTool, Tool, ToolVerdict, parse_tool_args, schema_for};
pub use result::{Outcome, ToolResult, plain_summary, spill_content};
pub use registry::{ToolEntry, ToolRegistry};
