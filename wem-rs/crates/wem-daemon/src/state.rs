//! WS 共享状态 — 持有 AgentHub（ws + init 共用）
//!
//! 聊天室请求类型（CreateChatRoomRequest）在 wem-protocol。

use std::sync::{Arc, RwLock};

use wem_core::agent::hub::AgentHub;
use wem_protocol::audio::AudioConfig;

/// WS 共享状态
pub struct AgentState {
    pub runtime: Arc<AgentHub>,
    /// ASR provider 配置快照（wem.json audio 段；config_watcher 与
    /// audio.config.write 落盘后同步刷新，transcribe 请求读这里）
    pub audio: Arc<RwLock<AudioConfig>>,
}
