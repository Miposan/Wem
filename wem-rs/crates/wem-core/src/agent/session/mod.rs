//! Session — 会话数据侧（账本容器 + 事件类型 + 生命周期）
//!
//! 模块组织：
//! - 本文件 — Session（纯账本句柄：身份与归属；消息投影不住这里——
//!   内存上下文由 ContextManager 拥有，恢复时重放重建喂给它）
//! - events — SessionEvent（事件流载荷模型；权威数据在 session_events 表）
//! - manager — SessionManager（装载/卸载 + 事件追加 + 惰性物化/惰性 resume）
//!
//! AgentConfig / SessionSummary / UserContext / MessageSource 等协议类型在
//! wem-protocol::session。执行实体 AgentRuntime 在 agent::runtime（与数据侧
//! 平级，不属本域）。

use std::path::PathBuf;

pub mod events;
pub mod manager;

pub use events::{SessionEvent, LoopEndReason};
pub use manager::{SessionManager, MAIN_ACTOR, USER_ACTOR};

/// 会话（纯账本句柄：身份 + 归属）
///
/// 消息不落在这里：事实的唯一存身处是事件流（DB），运行时投影（带来源的
/// 上下文）由 ContextManager 拥有。落盘走 SessionManager 的
/// append_session_event（唯一写入路径）
pub struct Session {
    pub id: String,
    /// 工作空间路径（None = 全局 session）
    pub workspace: Option<PathBuf>,
}

impl Session {
    pub fn new(id: String, workspace: Option<PathBuf>) -> Self {
        Self { id, workspace }
    }
}
