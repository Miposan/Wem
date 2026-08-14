//! Session — 会话生命周期管理
//!
//! 模块组织：
//! - [`types`] — SessionConfig / SessionState / SessionSummary / UserContext / PendingApproval
//! - [`event`] — AgentEvent / Phase（流式事件 + 阶段枚举）
//! - [`session`] — Session struct（单会话状态）
//! - [`manager`] — SessionManager（创建/查找/持久化/恢复）

pub mod event;
pub mod manager;
pub mod session;
pub mod types;

pub use event::{AgentEvent, Phase, SessionState};
pub use manager::SessionManager;
pub use session::Session;
pub use types::{BlockPreview, PendingApproval, SessionConfig, SessionSummary, UserContext};
