//! audio 的统一入口 — 按配置选后端、校验、分发
//!
//! 策略全在这里：空音频 / 大小上限 / 选后端 / key 解析 / wire 路由。
//! 后端实现在 local.rs（本地 SenseVoice）与 openai.rs（HTTP），选型在 selection.rs。

use wem_protocol::audio::{ActiveBackend, AudioConfig, AudioError, AudioStatus, AudioWire, TranscribeSegment};

use super::local;
use super::openai;
use super::selection;

/// base64 直传的音频上限（语音输入短音频；会议长音频由客户端分段）
const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;

/// 转写：WAV 字节（客户端解码好的 16k mono PCM16）→ 分段结果。
/// speaker 现恒为 0（单说话人）——说话人分离（diarization，sherpa-onnx
/// 声纹聚类）启用后变为真实编号，接口形状不变，消费方无感
pub async fn transcribe(cfg: &AudioConfig, audio: &[u8]) -> Result<Vec<TranscribeSegment>, AudioError> {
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
            Ok(vec![TranscribeSegment { speaker: 0, text }])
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

// ─── 内部 ──────────────────────────────────────────────────────

/// 解析 provider 的 API key：明文 api_key 优先，否则读 env_key 环境变量
fn resolve_api_key(provider: &wem_protocol::audio::AudioProvider) -> Option<String> {
    if let Some(k) = &provider.api_key
        && !k.is_empty() {
            return Some(k.clone());
        }
    provider
        .env_key
        .as_ref()
        .and_then(|name| std::env::var(name).ok())
        .filter(|v| !v.is_empty())
}
