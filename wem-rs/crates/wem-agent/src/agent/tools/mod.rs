//! Tools — Agent 能力层
//!
//! 三块：
//! - layer — 接口与登记：声明面、参数解析、调用环境与结果、登记表、可见性、
//!   编辑守卫、外部来源
//! - shared — 被多个工具共用的概念：路径解析、来源披露状态、web 的 HTTP 与 URL 守卫
//! - builtin — 每个工具一个文件；有多面的工具是 foo.rs 加同名目录
//!
//! 名字仍从这里转出：crate 其余部分用 crate::agent::tools::X，不必关心分块。
//!
//!（agent 管理工具在会话域：sessions/agent_tools.rs）

pub(crate) mod builtin;
pub(crate) mod layer;
pub(crate) mod shared;

pub use layer::mcp;
pub(crate) use layer::{
    args, context, edit_guard, file_tracker, interface, registry, result, spec, tool_surface,
};
pub(crate) use shared::{paths, source_disclosure, web_http};

pub use context::{
    AskSink, HistoryQuery, HistoryQuerySource, HistoryRecord, HistorySearchHit, SnapshotSink,
    SourceViewSource, ToolContext, ToolEnv, ToolIdent, ToolResources,
};
pub use interface::{FsTool, ShellTool, Tool, parse_tool_args, schema_for};
pub use mcp::McpManager;
pub use registry::{ToolEntry, ToolHandler, ToolOrigin, ToolRegistry};
pub use result::{Outcome, ToolResult, plain_summary};
pub use spec::{SourceStatus, SourceView, ToolOperationView, ToolSpec};
pub use tool_surface::{AgentToolSet, ToolRole, is_core_source};

#[cfg(test)]
pub(crate) use layer::test_support;
