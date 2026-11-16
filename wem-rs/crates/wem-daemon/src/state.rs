//! WS 共享状态 — 持有内核执行中枢 SessionManager（ws + init 共用）
//!
//! 会话请求类型（CreateSessionRequest）在 wem-protocol。

use std::sync::{Arc, RwLock};

use wem_core::agent::SessionManager;
use wem_protocol::audio::AudioConfig;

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
    /// ASR provider 配置快照（wem.json audio 段；config_watcher 与
    /// audio.config.write 落盘后同步刷新，transcribe 请求读这里）
    pub audio: Arc<RwLock<AudioConfig>>,
    /// 会话默认值快照（启动时取一次；变更需重启——与 MCP server 列表同款纪律）
    pub agent_defaults: Arc<RwLock<AgentDefaults>>,
}
