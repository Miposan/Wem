//! Tools — Agent 能力层
//!
//! 模块组织：
//! - types — Tool trait + ToolContext + ToolResult + ToolCategory（共享类型）
//! - registry — ToolRegistry（注册表 + 过滤 + 持久进程/文件追踪/store）
//! - agent_ops — agent 管理（spawn/list/log/cancel/通信；AgentControl 回调注入）
//! - mcp — 外部工具来源（MCP server 连接 → 工具注入注册表）
//! - 各工具实现文件（file_ops / shell_ops / search_ops / exec_ops / knowledge_ops / ...）

pub mod agent_ops;
pub mod types;
pub mod mcp;
pub mod registry;
pub mod exec_ops;
pub mod file_tracker;
pub mod apply_patch;
pub mod file_ops;
pub mod shell_ops;
pub mod search_ops;
pub mod current_time;
pub mod knowledge_ops;
pub mod web_ops;

pub use types::{Tool, ToolContext, ToolResult, ToolCategory, schema_for};
pub use registry::ToolRegistry;
