//! Session — 会话域（房间模型：一个文件一个概念）
//!
//! 房间模型：会话是一个房间，名下成员（一个主 agent + 若干子 agent）平铺在
//! Session 的成员登记表里；组织归房间，AgentRuntime 是纯执行实体。
//!
//! 模块组织（一个概念一个文件，打开文件名即知内容）：
//! - agent_message_log — AgentMessageLog：一个 agent 的 Message 历史（追加/重放/删除）
//! - session — Session：会话（定义 + AgentEntry 成员行 + 全部方法，分栏组织）
//! - manager — SessionManager：会话表与生命周期 + 装配 + 全局操作 + 对外服务窗口
//! - control — SessionControl：AgentControl 的实现（工具回调按 id 路由到会话）
//! - watchers — 两个独立的监听循环（后台任务回流 / 子 agent 空闲休眠）
//! - session_deps — SessionDeps：装配时注入的会话依赖；与 Session 私有执行资源分开
//! - input_commands — 待处理输入的写入指令 + 参与者常量
//! - types — 对外接口的数据形状（错误类型 + 响应摘要）
//!
//! 边界：SessionManager 管所有会话与装配，Session 管单个会话的一切。
//! 执行实体 AgentRuntime 在 agent::runtime，内存上下文在 ContextManager；
//! 数据在 agent_messages / sessions 表。

pub mod agent_message_log;
pub mod agent_tools;
pub mod catalog;
pub mod commands;
pub mod control;
pub mod history;
pub mod input_commands;
pub mod manager;
pub mod session;
pub mod session_deps;
pub mod snapshots;
pub mod types;
pub mod watchers;

#[cfg(test)]
mod e2e_tests;

pub use catalog::SessionCatalog;
pub use commands::SessionCommandService;
pub use history::{HistoryAction, HistoryActionRow, HistoryWrite};
pub use input_commands::{InputCommand, MAIN_ACTOR, USER_ACTOR};
pub use manager::{SessionManager, SessionManagerConfig};
pub use session::Session;
pub use snapshots::{SnapshotEntry, SnapshotManifest, SnapshotStore};
pub use types::{
    ReloadSummary, ResolvePermissionError, ResolveQuestionError, SnapshotError, StartChatError,
    UpdateContextError,
};

// 会话全景类型在 wem-protocol（客户端 /agents 消费，不依赖内核）——
// 内核侧直接引用协议类型，这里 re-export 保持调用点不变
pub use wem_protocol::session::{RosterEntry, SessionRoster};
