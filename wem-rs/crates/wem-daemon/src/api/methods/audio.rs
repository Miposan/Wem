//! audio.*：语音识别（转写 + 状态 + 配置读写）。
//!
//! 薄分发：解参数 → 读配置快照 → 调 wem_agent::audio 统一接口 → 错误映射。
//! 选后端 / key 解析 / 大小校验 / wire 路由的策略全部在 core。
//! config.read/write 与 agent.config.* 同一表单语义：api_key 打码外泄、写回时
//! 打码值还原旧 key，原子落盘后同步刷新内存快照。

use serde_json::{Value, json};

use wem_agent::audio::AudioError;
use wem_protocol::wire::agent::audio::{
    AudioConfigSummary, AudioSection, TranscribeParams, TranscribeResponse,
};

use super::secrets::{mask_secrets, restore_api_keys};
use crate::DaemonState;
use crate::api::error::AppError;
use crate::api::wire::projection::outbound::{audio_status_view, transcribe_segment_view};
use crate::api::wire::reply::{decode, decode_base64, to_value};

/// audio.status：当前生效后端 + 本地模型就绪状态（core 统一接口，与转写同源）
pub(crate) fn status() -> Result<Value, AppError> {
    let cfg = crate::config::file::load();
    let audio = crate::config::kernel::audio_config(&cfg.audio);
    to_value(audio_status_view(&wem_agent::audio::status(&audio)))
}

/// audio.transcribe：整段音频（base64）转成分段文本
pub(crate) async fn transcribe(params: &Value) -> Result<Value, AppError> {
    let p: TranscribeParams = decode(params)?;
    let audio = decode_base64(&p.audio_b64)
        .map_err(|e| AppError::BadRequest(format!("audio_b64 解码失败: {e}")))?;
    let cfg = crate::config::file::load();
    let audio_config = crate::config::kernel::audio_config(&cfg.audio);
    let segments = wem_agent::audio::transcribe(&audio_config, &audio)
        .await
        .map_err(audio_error)?;
    to_value(TranscribeResponse {
        segments: segments.iter().map(transcribe_segment_view).collect(),
    })
}

/// 领域错误 → 接口错误映射（类别决定错误码，附操作指引）
fn audio_error(e: AudioError) -> AppError {
    match e {
        AudioError::NotConfigured => AppError::BadRequest(
            "未配置语音识别（设置 → 语音，或放置本地模型到数据根 models/asr/）".to_string(),
        ),
        AudioError::EmptyAudio => AppError::BadRequest("音频内容为空".to_string()),
        AudioError::MissingKey { provider } => AppError::BadRequest(format!(
            "语音识别 provider「{provider}」缺少 API key（配置 api_key 或 env_key）"
        )),
        AudioError::AudioTooLarge { size_mb, limit_mb } => AppError::BadRequest(format!(
            "音频过大（{size_mb}MB，上限 {limit_mb}MB）；长录音请分段转写"
        )),
        AudioError::Provider(msg) => AppError::Internal(msg),
    }
}

/// audio.config.read：语音配置表单数据源（api_key 打码成 ***尾4，原文不外泄）
pub(crate) fn config_read() -> Result<Value, AppError> {
    let mut full = crate::config::file::read_config_value().map_err(AppError::BadRequest)?;
    if let Some(audio) = full.get_mut("audio") {
        mask_secrets(audio);
    }
    to_value(AudioSection {
        audio: full.get("audio").cloned().unwrap_or(json!({})),
    })
}

/// audio.config.write：只覆盖 audio.providers / audio.default 两个字段，文件其余
/// 内容原样保留。api_key 打码值（*** 开头）还原成旧值后原子落盘，同步刷新内存快照
pub(crate) async fn config_write(params: &Value, state: &DaemonState) -> Result<Value, AppError> {
    #[derive(serde::Deserialize)]
    struct WriteParams {
        audio: Value,
    }
    let p: WriteParams = decode(params)?;
    // 与 agent.config.write 共用同一提交顺序（构建并应用 → 落盘 → 失败回滚）；
    // apply 已同步 state.audio，这里不再自己写一遍
    let (cfg, _) = crate::config::commit::edit_section(state, "audio", |old, new| {
        if let Some(providers) = p.audio.get("providers").cloned() {
            let mut providers = providers;
            if let Some(arr) = providers.as_array_mut() {
                restore_api_keys(arr, old);
            }
            new["providers"] = providers;
        }
        if let Some(d) = p.audio.get("default") {
            new["default"] = d.clone();
        }
        Ok(())
    })
    .map_err(AppError::BadRequest)?;
    let count = cfg.audio.providers.len();
    let active = cfg.audio.active().map(|p| p.id.clone());
    to_value(AudioConfigSummary {
        ok: true,
        provider_count: count,
        active,
    })
}
