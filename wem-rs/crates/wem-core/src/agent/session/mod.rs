//! Session — 会话域（会话对象 + 事件类型 + 生命周期）
//!
//! 模块组织：
//! - manager — Session（会话对象：持 agent 运行时与事件通道）+ SessionManager
//!   （容器与生命周期：建/装/卸/销毁 + 事件追加 + 惰性物化/惰性 resume）
//! - events — SessionEvent（事件流载荷模型；权威数据在 session_events 表，
//!   Message 事件带来源标注 MessageSource——重放恢复后上下文仍知每条从哪来）
//!
//! 分工：SessionManager 管所有会话（集合与生命周期），Session 管自己
//! （运行期状态、事件通道、名下执行单元的内存部分）。执行实体 AgentRuntime
//! 在 agent::runtime，内存上下文在 ContextManager；数据在 session_events /
//! sessions 表。AgentConfig / SessionSummary / MessageSource 在 wem-protocol::session。

pub mod events;
pub mod manager;

pub use events::{SessionEvent, LoopEndReason};
pub use manager::{Session, SessionManager, MAIN_ACTOR, USER_ACTOR};

// 会话全景类型在 wem-protocol（客户端 /agents 消费，不依赖内核）——
// 内核侧直接引用协议类型，这里 re-export 保持 session::SessionRoster 的调用点不变
pub use wem_protocol::session::{RosterEntry, SessionRoster};
