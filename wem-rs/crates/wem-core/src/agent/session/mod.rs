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

// ─── 会话全景（名下执行单元）────────────────────────────────────

/// 会话名下执行单元的一览（进程表视图）。内存部分由 Session::roster 产出；
/// 后台 bash 的登记在 background_tasks 表，由调用方补齐（见 hub.session_roster）
#[derive(Debug, Clone)]
pub struct SessionRoster {
    pub main_agent: RosterEntry,
    /// fork 出生 / 派发出生的 Sub agent（随 fork 与子 agent 实施接入）
    pub sub_agents: Vec<RosterEntry>,
    /// 后台 bash（登记表行投影）
    pub background_bash: Vec<RosterEntry>,
}

/// 单个执行单元的登记条目
#[derive(Debug, Clone)]
pub struct RosterEntry {
    pub id: String,
    /// 用户可见摘要（主 agent = 状态描述；Sub = 任务摘要；bash = 命令串）
    pub summary: String,
    /// 状态字串（主 agent 用 AgentState 序列化名；bash 用登记状态列）
    pub status: String,
}
