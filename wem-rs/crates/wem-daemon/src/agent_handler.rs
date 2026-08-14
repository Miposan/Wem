//! Agent 共享类型（供 ws.rs + init.rs 使用）
//!
//! 原 HTTP REST handler 已删除（WS JSON-RPC 是唯一通道，REST agent 路由重复且无人使用）。
//! 保留的类型：AgentState（WS 共享状态）、AgentConfigInfo（给前端展示的配置信息）。
//! 创建会话请求类型（CreateSessionRequest）在 wem-protocol。

use std::sync::Arc;

use serde::Serialize;

use wem_core::agent::runtime::AgentRuntimeHub;

/// WS 共享状态，持有 AgentRuntime 和配置信息
pub struct AgentState {
    pub runtime: Arc<AgentRuntimeHub>,
    pub config_info: AgentConfigInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentConfigInfo {
    pub provider: String,
    pub model: String,
    pub max_tokens: u32,
    pub max_context_tokens: u32,
}
