//! WS 共享状态 — 持有内核执行中枢 SessionManager（ws + init 共用）
//!
//! 会话请求类型（CreateSessionRequest）在 wem-protocol。

use std::sync::{Arc, RwLock};

use wem_agent::agent::SessionManager;
use wem_protocol::agent::audio::AudioConfig;

use crate::mcp_align::McpAligner;

/// 会话默认值快照（wem.json [agent] 的相关字段；新建会话时填进 AgentConfig）
#[derive(Debug, Clone, Default)]
pub(crate) struct AgentDefaults {
    /// 容灾备选模型（主模型重试耗尽后切它重试一次）
    pub fallback_model: Option<String>,
    /// 单次 Run 的 token 预算（input+output 累计；超限暂停本轮）
    pub budget_tokens: Option<u64>,
}

/// WS 共享状态
pub(crate) struct DaemonState {
    pub session_manager: Arc<SessionManager>,
    /// MCP 对齐的投递端：配置热重载与设置页保存只把最新期望投进来就返回，
    /// 连接与发现的账由它背后那条循环付（McpManager 住在循环里）
    pub mcp_align: McpAligner,
    /// ASR provider 配置快照（wem.json audio 段；config_watcher 与
    /// audio.config.write 落盘后同步刷新，transcribe 请求读这里）
    pub audio: Arc<RwLock<AudioConfig>>,
    /// 会话默认值快照（启动时取一次；变更需重启）
    pub agent_defaults: Arc<RwLock<AgentDefaults>>,
}
