//! Agent 共享类型（供 ws.rs + main.rs 使用）
//!
//! 原 HTTP REST handler 已删除（WS JSON-RPC 是唯一通道，REST agent 路由重复且无人使用）。
//! 保留的类型：AgentState（WS 共享状态）、AgentConfigInfo、CreateSessionReq（WS 参数解码）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};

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

/// 创建会话的参数（ws.rs agent.sessions.create 解码用）
#[derive(Debug, Deserialize)]
pub struct CreateSessionReq {
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub max_context_tokens: Option<u32>,
    pub system_prompt: Option<String>,
    pub working_dir: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
}
