//! re-export 协议会话类型 + 运行时状态

// 协议类型（定义在 wem-protocol，客户端/服务端共享）
pub use wem_protocol::session::{AgentConfig, BlockPreview, SessionSummary, UserContext};

/// 等待用户审批的工具调用（运行时状态，oneshot channel 将决定传回 AgentLoop）
pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub tx: tokio::sync::oneshot::Sender<crate::agent::permission::ApprovalDecision>,
}
