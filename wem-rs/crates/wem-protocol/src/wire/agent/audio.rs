//! Audio 的 RPC 形状 — audio.transcribe / audio.status / audio.config.*
//!
//! 上层只见 audio.transcribe 一个 RPC，客户端无感后端是谁。wem.json 的 audio 段
//! （provider 列表、选谁干活）是配置形状，在 crate::settings；这里只有出线的部分：
//! 参数、应答，以及 daemon 翻译成错误码的域错误。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::settings::AudioBackend;

// ─── RPC（audio.* 命名空间）────────────────────────────────────

/// audio.transcribe 参数。音频恒为 WAV（客户端 WebAudio 解码重采样后的
/// 16k mono PCM；daemon 零解码器依赖），语言两端自动检测。base64 直传
/// 限短音频（语音输入），长音频（会议）由客户端分段
#[derive(Debug, Deserialize)]
pub struct TranscribeParams {
    /// WAV 音频的 base64
    pub audio_b64: String,
}

/// audio.transcribe 响应：分段结果（speaker 为说话人分离的接口位，
/// 启用前恒 0）
#[derive(Debug, Serialize)]
pub struct TranscribeResponse {
    pub segments: Vec<TranscribeSegment>,
}

#[derive(Debug, Serialize)]
pub struct TranscribeSegment {
    pub speaker: u8,
    pub text: String,
}

/// audio.status RPC 的应答体
#[derive(Debug, Serialize)]
pub struct AudioStatus {
    /// 当前生效后端（None = 无配置且本地模型不在位）
    pub active: Option<ActiveBackend>,
    /// 本地模型文件是否就绪（只查文件不加载）
    pub local_ready: bool,
    /// 本地模型目录名
    pub local_model: String,
}

#[derive(Debug, Serialize)]
pub struct ActiveBackend {
    pub id: String,
    pub wire: AudioBackend,
}

/// audio.config.read 的返回：wem.json 的 [audio] 段原文（api_key 已打码）。
/// 段里的形状由配置文件决定，只有外层这一个键进类型（同 AgentSection）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct AudioSection {
    pub audio: Value,
}

/// audio.config.write 的返回：写完之后生效的后端数与当前默认后端
///（active = 那个后端的 id；没有可用后端时为 null）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioConfigSummary {
    pub ok: bool,
    pub provider_count: usize,
    pub active: Option<String>,
}

/// audio 域错误（daemon 映射到 RPC 错误码；客户端按类别提示）
#[derive(Debug)]
pub enum AudioError {
    /// 无任何可用后端（无配置且本地模型不在位）
    NotConfigured,
    /// 输入音频为空
    EmptyAudio,
    /// provider 缺少 API key（api_key/env_key 都没给）
    MissingKey { provider: String },
    /// 单次音频超上限（长录音客户端分段）
    AudioTooLarge { size_mb: usize, limit_mb: usize },
    /// 下游失败（HTTP 服务 / 本地推理），带原始信息
    Provider(String),
}
