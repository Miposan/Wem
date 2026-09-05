//! Audio — 语音识别（ASR）领域模块
//!
//! 上收 provider 体系的产品级能力：语音输入（agent 会话说话转文字）和
//! 会议转写共用 audio.transcribe 一个入口，内部按 provider 的 wire 路由。
//! 当前实现 openai wire（云端 API）；local wire（本地推理，sherpa-onnx /
//! 语音大模型运行时）是 ASR 本地专项，届时在此扩展。

mod local;
mod openai;

use wem_protocol::audio::{AudioProvider, AudioWire};

/// 转写入口：按 provider 的 wire 路由到具体实现。
/// audio 为 WAV 字节（客户端 WebAudio 解码重采样后的 16k mono PCM）。
pub async fn transcribe(
    provider: &AudioProvider,
    key: &str,
    audio: &[u8],
    mime: &str,
    language: Option<&str>,
) -> Result<String, String> {
    match provider.wire {
        AudioWire::Openai => {
            openai::transcribe(provider, key, audio, mime, language).await
        }
        AudioWire::Local => local::transcribe(provider, audio).await,
    }
}

/// 本地模型就绪状态（设置界面展示；只查文件不加载）
pub fn local_model_ready(model_name: &str) -> bool {
    local::is_model_ready(model_name)
}

/// 预热本地 recognizer（daemon 启动时对就绪模型调用，秒级加载挪出首次转写）
pub async fn warmup_local(model_name: &str) -> Result<(), String> {
    local::warmup(model_name).await
}

/// 解析 provider 的 API key：明文 api_key 优先，否则读 env_key 环境变量。
/// 两者都没有返回 None（调用方报"未配置"）
pub fn resolve_api_key(provider: &AudioProvider) -> Option<String> {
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
