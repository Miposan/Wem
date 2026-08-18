//! Tools — Agent 能力层
//!
//! 模块组织：
//! - context — Tool trait + ToolContext + ToolResult + ToolCategory
//! - registry — ToolRegistry（注册表 + 过滤 + 持久进程/文件追踪/store）
//! - 各工具实现文件（file_ops / shell_ops / search_ops / exec_ops / knowledge_ops / ...）

pub mod context;
pub mod registry;
pub mod exec_ops;
pub mod file_tracker;
pub mod apply_patch;
pub mod file_ops;
pub mod shell_ops;
pub mod search_ops;
pub mod context_tool;
pub mod current_time;
pub mod knowledge_ops;
pub mod web_ops;

pub use context::{Tool, ToolContext, ToolResult, ToolCategory, schema_for};
pub use registry::ToolRegistry;
