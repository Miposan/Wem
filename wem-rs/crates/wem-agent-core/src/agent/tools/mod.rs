//! Tools — Agent 能力层
//!
//! 只放工具平台：Tool trait、声明面、参数解析、调用环境与结果、
//! ToolRegistry 登记表、可见性、编辑守卫与编辑快照、组装出口的结果配对。
//! 具体工具（builtin）与外部来源的
//! 客户端（mcp）在 wem-agent——平台不认识任何具体工具，装配期由业务注册。
//!
//! 名字仍从这里转出：crate 其余部分用 crate::agent::tools::X，不必关心分块。
//!
//!（agent 管理工具在会话域：sessions/agent_tools.rs）

mod layer;

pub use layer::artifact::{ArtifactError, ArtifactStore};
pub use layer::edit_snapshot::EditSnapshotStore;
pub(crate) use layer::pairing::{sanitize_model_messages, sanitize_transferred_messages};
pub use layer::{args, context, interface, registry, result};
pub use layer::{edit_guard, file_tracker};
pub(crate) use layer::{spec, tool_surface};

pub use context::{
    AskSink, EventSink, HistoryQuery, HistoryQuerySource, HistoryRecord, HistorySearchHit,
    SnapshotSink, SourceViewSource, ToolContext, ToolEnv, ToolIdent, ToolResources,
};
pub use interface::Tool;
pub use interface::{FsTool, ShellTool};
pub use interface::{parse_tool_args, schema_for};
pub use registry::{ToolEntry, ToolHandler, ToolOrigin, ToolRegistry};
pub use result::{Outcome, ToolResult, plain_summary};
pub use spec::{SourceStatus, SourceView, ToolOperationView, ToolSpec};
pub use tool_surface::{AgentToolSet, ToolSurface, is_core_source};
