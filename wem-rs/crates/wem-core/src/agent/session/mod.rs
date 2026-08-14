//! Session — 对话历史 + Agent 运行时
//!
//! 三层分离：
//! - [`history`] — Session（纯对话历史，持久化数据）
//! - [`runtime`] — AgentRuntime（运行时状态，内存临时）+ PendingApproval（审批等待）
//! - [`manager`] — SessionManager（数据 CRUD + 运行时生命周期）
//!
//! AgentConfig / SessionSummary / UserContext / AgentEvent / SessionState 等
//! 协议类型定义在 wem-protocol（客户端↔服务端共享），使用方直接从那里 import。

pub mod manager;
pub mod runtime;
mod history;

pub use manager::SessionManager;
pub use runtime::{AgentRuntime, PendingApproval};
pub use history::Session;
