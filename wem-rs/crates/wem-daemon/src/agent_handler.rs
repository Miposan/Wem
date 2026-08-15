//! Agent 共享类型（供 ws + init 使用）
//!
//! WS 共享状态（AgentHub + 给前端展示的配置信息）。
//! 聊天室请求类型（CreateChatRoomRequest）在 wem-protocol。

use std::sync::Arc;

use serde::Serialize;

use wem_core::agent::hub::AgentHub;

/// WS 共享状态，持有 AgentHub 和配置信息
pub struct AgentState {
    pub runtime: Arc<AgentHub>,
    pub config_info: AgentConfigInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentConfigInfo {
    pub provider: String,
    pub model: String,
    pub max_tokens: u32,
    pub max_context_tokens: u32,
}
