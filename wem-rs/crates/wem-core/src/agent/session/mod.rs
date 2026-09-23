//! Session — 会话数据侧（账本 + 事件类型 + 生命周期）
//!
//! 模块组织：
//! - events — SessionEvent（事件流载荷模型；权威数据在 session_events 表，
//!   Message 事件带来源标注 MessageSource——重放恢复后上下文仍知每条从哪来）
//! - manager — SessionManager（装载/卸载 + 事件追加 + 惰性物化/惰性 resume）
//!
//! 会话的运行期拆解：执行实体（AgentRuntime，agent::runtime）持有内存上下文
//! （ContextManager）；持久化走 SessionManager 的 append_session_event（唯一
//! 写入路径）；运行期只需要 session_id 字符串——Session 句柄已退役。
//! AgentConfig / SessionSummary / MessageSource 等协议类型在 wem-protocol::session。

pub mod events;
pub mod manager;

pub use events::{SessionEvent, LoopEndReason};
pub use manager::{SessionManager, MAIN_ACTOR, USER_ACTOR};
