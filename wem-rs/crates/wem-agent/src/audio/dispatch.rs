//! audio 的统一入口 — 按配置选后端、校验、分发
//!
//! 策略全在这里：空音频 / 大小上限 / 选后端 / key 解析 / wire 路由。
//! 后端实现在 local.rs（本地 SenseVoice）与 openai.rs（HTTP），选型在 selection.rs。

use super::config::{AudioBackend, AudioConfig, AudioProvider};

use super::local;
use super::openai;
use super::selection;

// ─── 出线的形状 ────────────────────────────────────────────────

/// 转写出的一个分段（speaker 为说话人分离的接口位，启用前恒 0）
#[derive(Debug)]
pub struct TranscribeSegment {
    pub speaker: u8,
    pub text: String,
}

/// audio.status 的结果：当前生效后端 + 本地模型就绪状态
#[derive(Debug)]
pub struct AudioStatus {
    /// 当前生效后端（None = 无配置且本地模型不在位）
    pub active: Option<ActiveBackend>,
    /// 本地模型文件是否就绪（只查文件不加载）
    pub local_ready: bool,
    /// 本地模型目录名
    pub local_model: String,
}

/// 当前生效的后端：谁的配置在干活
#[derive(Debug)]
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

/// base64 直传的音频上限（语音输入短音频；会议长音频由客户端分段）
const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;

/// 转写：WAV 字节（客户端解码好的 16k mono PCM16）→ 分段结果。
/// speaker 现恒为 0（单说话人）——说话人分离（diarization，sherpa-onnx
/// 声纹聚类）启用后变为真实编号，接口形状不变，消费方无感
pub async fn transcribe(
    cfg: &AudioConfig,
    audio: &[u8],
) -> Result<Vec<TranscribeSegment>, AudioError> {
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
        AudioBackend::Openai => {
            let key = resolve_api_key(&provider).ok_or_else(|| AudioError::MissingKey {
                provider: provider.id.clone(),
            })?;
            let text = openai::transcribe(&provider, &key, audio)
                .await
                .map_err(AudioError::Provider)?;
            // 云端 API 返回整段文本，无分段/说话人——包装成单段统一形状
            Ok(vec![TranscribeSegment { speaker: 0, text }])
        }
        AudioBackend::Local => local::transcribe(&provider, audio)
            .await
            .map_err(AudioError::Provider),
    }
}

/// 能力状态（设置界面展示）：当前生效后端 + 本地模型就绪
pub fn status(cfg: &AudioConfig) -> AudioStatus {
    AudioStatus {
        active: selection::select(cfg).map(|p| ActiveBackend {
            id: p.id,
            wire: p.wire,
        }),
        local_ready: local::is_model_ready(cfg.local_model_name()),
        local_model: cfg.local_model_name().to_string(),
    }
}

// ─── 内部 ──────────────────────────────────────────────────────

/// 解析 provider 的 API key：明文 api_key 优先，否则读 env_key 环境变量
fn resolve_api_key(provider: &AudioProvider) -> Option<String> {
    if let Some(k) = &provider.api_key
        && !k.is_empty()
    {
        return Some(k.clone());
    }
    provider
        .env_key
        .as_ref()
        .and_then(|name| std::env::var(name).ok())
        .filter(|v| !v.is_empty())
}
