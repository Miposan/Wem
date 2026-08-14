//! Session — 对话历史 + Agent 运行时
//!
//! 三层分离：
//! - [`session`] — Session（纯对话历史，持久化数据）
//! - [`types`] — AgentConfig（agent 能力配置）+ 辅助类型
//! - [`runtime`] — AgentRuntime（运行时状态，内存临时）
//! - [`manager`] — SessionManager（数据 CRUD + 运行时生命周期）
//! - [`event`] — AgentEvent / Phase / SessionState（流式事件 + 状态枚举）

pub mod event;
pub mod manager;
pub mod runtime;
pub mod session;
pub mod types;

pub use event::{AgentEvent, Phase, SessionState};
pub use manager::SessionManager;
pub use runtime::AgentRuntime;
pub use session::Session;
pub use types::{AgentConfig, BlockPreview, PendingApproval, SessionSummary, UserContext};
