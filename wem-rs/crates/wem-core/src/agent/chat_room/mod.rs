//! ChatRoom — 聊天室（群聊式任务容器）
//!
//! 模块组织：
//! - 本文件 — ChatRoom（容器实体 + 内存派生消息视图，非权威）
//! - [`events`] — ChatRoomEvent（事件流载荷模型；权威数据在 chat_room_events 表）
//! - [`runtime`] — AgentRuntime（运行时状态：权限/审批/请求去重）+ PendingApproval
//! - [`manager`] — ChatRoomManager（装载/卸载 + 事件追加 + 惰性物化/惰性 resume）
//!
//! AgentConfig / ChatRoomSummary / UserContext 等协议类型在 wem-protocol::room。

use std::path::PathBuf;

use wem_protocol::message::Message;

pub mod events;
pub mod manager;
pub mod runtime;

pub use events::{ChatRoomEvent, TurnEndReason};
pub use manager::{ChatRoomManager, MAIN_ACTOR, USER_ACTOR};
pub use runtime::{AgentRuntime, PendingApproval};

// ─── ChatRoom 实体（容器 + 内存派生视图）──────────────────────


/// 聊天室（容器 + 内存派生视图）
pub struct ChatRoom {
    pub id: String,
    /// 工作空间路径（None = 全局 room）
    pub workspace: Option<PathBuf>,
    /// 派生消息视图（内存缓存；真实来源是事件流，压缩 boundary 后刷新）
    pub messages: Vec<Message>,
}

impl ChatRoom {
    pub fn new(id: String, workspace: Option<PathBuf>) -> Self {
        Self { id, workspace, messages: Vec::new() }
    }

    /// 从 DB 装载（resume）：派生视图已折叠好
    pub fn from_derived(id: String, workspace: Option<PathBuf>, messages: Vec<Message>) -> Self {
        Self { id, workspace, messages }
    }

    pub fn push_message(&mut self, msg: Message) {
        self.messages.push(msg);
    }

    /// 应用压缩边界：派生视图刷新为「摘要 + 保留尾部」
    /// （事件流的 CompactBoundary 已由调用方追加，这里只刷新内存缓存）
    pub fn apply_compact(&mut self, summary: Message, retained_tail: Vec<Message>) {
        let mut next = Vec::with_capacity(retained_tail.len() + 1);
        next.push(summary);
        next.extend(retained_tail);
        self.messages = next;
    }
}
