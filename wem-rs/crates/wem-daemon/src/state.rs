//! WS 共享状态 — 持有内核执行中枢 SessionManager（ws + init 共用）
//!
//! 会话请求类型（CreateSessionRequest）在 wem-protocol。

use std::sync::{Arc, RwLock};

use wem_core::agent::SessionManager;
use wem_protocol::audio::AudioConfig;

/// WS 共享状态
pub struct DaemonState {
    pub session_manager: Arc<SessionManager>,
    /// ASR provider 配置快照（wem.json audio 段；config_watcher 与
    /// audio.config.write 落盘后同步刷新，transcribe 请求读这里）
    pub audio: Arc<RwLock<AudioConfig>>,
}
