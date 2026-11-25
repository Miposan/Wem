//! layer — 工具层的接口与登记。
//!
//! 写工具的人只读这个目录：声明面（interface）、参数解析（args）、调用环境与结果
//! （context / result）、模型可见规格（spec）、登记表（registry）、可见性
//! （tool_surface）、编辑守卫（edit_guard）、读过的指纹（file_tracker）、
//! 外部来源（mcp）、单元测试共用的夹具（test_support，只在测试时编译）。

pub(crate) mod args;
pub(crate) mod context;
pub(crate) mod edit_guard;
pub(crate) mod file_tracker;
pub(crate) mod interface;
pub mod mcp;
pub(crate) mod registry;
pub(crate) mod result;
pub(crate) mod spec;
pub(crate) mod tool_surface;

pub(crate) use context::{HistoryQuery, HistoryRecord, HistorySearchHit, ToolContext};
pub(crate) use interface::{FsTool, ShellTool, Tool, parse_tool_args, schema_for};
pub(crate) use result::ToolResult;
pub(crate) use spec::{SourceStatus, SourceView, ToolOperationView, ToolSpec};
#[cfg(test)]
pub(crate) mod test_support;
