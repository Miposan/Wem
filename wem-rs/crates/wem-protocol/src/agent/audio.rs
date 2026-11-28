//! Audio 契约 — 语音识别（ASR）的配置与 RPC 类型
//!
//! 本地小模型为出厂默认兜底（离线免费，wire: local，专项实施），
//! 云端 API 为可选增强（wire: openai，OpenAI 兼容 transcriptions 接口）。
//! 上层只见 audio.transcribe 一个 RPC，客户端无感后端是谁。

use serde::{Deserialize, Serialize};

// ─── 配置（wem.json 的 audio 段）───────────────────────────────

/// ASR 运行方式。local（本地推理）是专项工程，当前只实现 openai
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioBackend {
    /// OpenAI 兼容 /audio/transcriptions（Groq、SiliconFlow 等）
    Openai,
    /// 本地推理（sherpa-onnx / 语音大模型运行时，ASR 本地专项实施）
    Local,
}

/// 单个 ASR provider 配置。与 LLM 的 ProviderInfo 平级但字段独立
/// （ASR 没有模型列表/思考参数，多了 wire 的 local 形态）
#[derive(Debug, Clone, Deserialize)]
pub struct AudioProvider {
    /// provider id（切换与 audio.default 引用）
    pub id: String,
    /// 显示名（缺省用 id）
    #[serde(default)]
    pub name: Option<String>,
    pub wire: AudioBackend,
    /// API base URL（wire: openai 用；local 忽略）
    #[serde(default)]
    pub base_url: String,
    /// 明文 API key（优先级高于 env_key，个人本地用方便）
    #[serde(default)]
    pub api_key: Option<String>,
    /// API key 的环境变量名（敏感信息不进 config，学 ProviderInfo.env_key）
    #[serde(default)]
    pub env_key: Option<String>,
    /// 模型名（如 whisper-1；SenseVoice 等）
    #[serde(default)]
    pub model: String,
}

/// wem.json 顶层 audio 段
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// 当前默认 provider id（缺省取第一个）
    pub default: Option<String>,
    #[serde(default)]
    pub providers: Vec<AudioProvider>,
}

impl AudioConfig {
    /// 当前生效的 provider：default 指定的 id 优先；未指定（或失效）时
    /// 本地 provider 兜底——本地小模型是出厂默认，API 是可选增强
    pub fn active(&self) -> Option<&AudioProvider> {
        if let Some(id) = &self.default
            && let Some(p) = self.providers.iter().find(|p| &p.id == id)
        {
            return Some(p);
        }
        self.providers
            .iter()
            .find(|p| p.wire == AudioBackend::Local)
            .or_else(|| self.providers.first())
    }

    /// 本地模型目录名：配置里 local provider 的 model，缺省约定 sense-voice
    pub fn local_model_name(&self) -> &str {
        self.providers
            .iter()
            .find(|p| p.wire == AudioBackend::Local)
            .map(|p| p.model.as_str())
            .filter(|m| !m.is_empty())
            .unwrap_or("sense-voice")
    }
}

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
