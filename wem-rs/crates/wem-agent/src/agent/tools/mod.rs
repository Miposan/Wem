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
//! - 每个工具一个目录（目录名即工具名，mod.rs 是工具本身与它的注册入口；
//!   需要的机器拆成同目录兄弟文件）；被多个工具共用的部分单独立概念文件
//!   （paths / source_disclosure / web_http）
//!
//!（agent 管理工具在会话域：sessions/agent_tools.rs）

pub mod apply_patch;
pub(crate) mod args;
pub mod ask_user;
pub mod context;
pub mod current_time;
pub mod edit_guard;
pub mod file_tracker;
pub mod glob;
pub mod grep;
pub mod history_search;
pub mod interface;
pub mod mcp;
pub(crate) mod paths;
pub mod read_file;
pub mod registry;
pub mod result;
pub mod shell_exec;
pub(crate) mod source_disclosure;
pub mod source_get;
pub mod source_list;
pub mod spec;
pub mod task_list;
pub mod task_output;
pub mod task_terminate;
pub mod timer;
pub mod tool_surface;
pub mod web_fetch;
pub(crate) mod web_http;
pub mod web_search;
pub mod write_file;

#[cfg(test)]
mod test_support;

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
