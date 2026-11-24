//! WS 共享状态 — 持有内核执行中枢 SessionManager（ws + init 共用）
//!
//! 会话请求类型（CreateSessionRequest）在 wem-protocol。

use std::sync::{Arc, RwLock};

use wem_agent::agent::SessionManager;
use wem_agent::agent::tools::McpManager;
use wem_protocol::agent::audio::AudioConfig;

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
    /// MCP server 的连接管理。配置热重载时由 config_file::apply 重新对齐，
    /// 所以它活过整个进程、且一开始就存在——哪怕配置里一个 server 都没有
    pub mcp: Arc<McpManager>,
    /// ASR provider 配置快照（wem.json audio 段；config_watcher 与
    /// audio.config.write 落盘后同步刷新，transcribe 请求读这里）
    pub audio: Arc<RwLock<AudioConfig>>,
    /// 会话默认值快照（启动时取一次；变更需重启）
    pub agent_defaults: Arc<RwLock<AgentDefaults>>,
}
