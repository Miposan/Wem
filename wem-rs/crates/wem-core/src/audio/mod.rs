//! Audio — 语音识别（ASR）领域模块
//!
//! 对上的统一接口（daemon 只经这三个函数访问，策略全部内部消化）：
//! - transcribe：转写唯一入口（选后端 / key 解析 / 大小校验 / wire 路由）
//! - status：能力状态（与 transcribe 同一 selection，见 selection.rs）
//! - warmup：预热本地模型（出厂默认备胎）
//!
//! 背景：语音输入（agent 会话说话转文字）与会议转写共用此域，
//! provider 体系承载（本地默认兜底 + 云端 API 增强），上层无感后端是谁。

mod local;
mod openai;
mod selection;

use serde::Serialize;

use wem_protocol::audio::{AudioConfig, AudioWire};

/// base64 直传的音频上限（语音输入短音频；会议长音频由客户端分段）
const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;

// ─── 对上接口 ──────────────────────────────────────────────────

/// 转写：WAV 字节（客户端解码好的 16k mono PCM16）→ 分段结果。
/// speaker 现恒为 0（单说话人）——说话人分离（diarization，sherpa-onnx
/// 声纹聚类）启用后变为真实编号，接口形状不变，消费方无感
pub async fn transcribe(cfg: &AudioConfig, audio: &[u8]) -> Result<Vec<SpeechSegment>, AudioError> {
    if audio.is_empty() {
        return Err(AudioError::EmptyAudio);
    }
    if audio.len() > MAX_AUDIO_BYTES {
        return Err(AudioError::AudioTooLarge {
            size_mb: audio.len() / 1024 / 1024,
            limit_mb: MAX_AUDIO_BYTES / 1024 / 1024,
        });
    }
    let provider = selection::select(cfg).ok_or(AudioError::NotConfigured)?;
    match provider.wire {
        AudioWire::Openai => {
            let key = resolve_api_key(&provider)
                .ok_or_else(|| AudioError::MissingKey { provider: provider.id.clone() })?;
            let text = openai::transcribe(&provider, &key, audio)
                .await
                .map_err(AudioError::Provider)?;
            // 云端 API 返回整段文本，无分段/说话人——包装成单段统一形状
            Ok(vec![SpeechSegment { speaker: 0, text }])
        }
        AudioWire::Local => local::transcribe(&provider, audio).await.map_err(AudioError::Provider),
    }
}

/// 能力状态（设置界面展示）：当前生效后端 + 本地模型就绪
pub fn status(cfg: &AudioConfig) -> AudioStatus {
    AudioStatus {
        active: selection::select(cfg).map(|p| ActiveBackend { id: p.id, wire: p.wire }),
        local_ready: local::is_model_ready(cfg.local_model_name()),
        local_model: cfg.local_model_name().to_string(),
    }
}

/// 预热本地 recognizer（懒加载的秒级成本挪到启动期；模型未放置时静默）
pub async fn warmup(cfg: &AudioConfig) {
    let _ = local::warmup(cfg.local_model_name()).await;
}

// ─── 类型 ──────────────────────────────────────────────────────

/// 转写结果分段（说话人分离的接口位：speaker 恒 0 直到 diarization 启用）
#[derive(Debug, Serialize, Clone)]
pub struct SpeechSegment {
    /// 说话人编号（0 起）
    pub speaker: u8,
    /// 该段文本
    pub text: String,
}

/// audio.status RPC 的应答体（可直接序列化）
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
    pub wire: AudioWire,
}

/// 领域错误（daemon 映射到 RPC 错误码；客户端按类别提示）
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

// ─── 内部策略 ──────────────────────────────────────────────────

/// 解析 provider 的 API key：明文 api_key 优先，否则读 env_key 环境变量
fn resolve_api_key(provider: &wem_protocol::audio::AudioProvider) -> Option<String> {
    if let Some(k) = &provider.api_key {
        if !k.is_empty() {
            return Some(k.clone());
        }
    }
    provider
        .env_key
        .as_ref()
        .and_then(|name| std::env::var(name).ok())
        .filter(|v| !v.is_empty())
}
