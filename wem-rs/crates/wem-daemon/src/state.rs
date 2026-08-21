//! WS 共享状态 — 持有 AgentHub（ws + init 共用）
//!
//! 聊天室请求类型（CreateChatRoomRequest）在 wem-protocol。

use std::sync::Arc;

use wem_core::agent::hub::AgentHub;

/// WS 共享状态
pub struct AgentState {
    pub runtime: Arc<AgentHub>,
}
