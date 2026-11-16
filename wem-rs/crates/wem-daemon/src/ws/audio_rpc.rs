//! audio.* — 语音识别 RPC（transcribe + 状态 + 配置读写）
//!
//! 薄分发层：解码参数 → 读配置快照 → 调 wem_core::audio 统一接口 →
//! 错误映射。选后端 / key 解析 / 大小校验 / wire 路由的策略全部在 core。
//! config.read/write 与 agent.config.* 同一表单语义：api_key 打码外泄、
//! 写回时打码值还原旧 key，原子落盘后同步刷新内存快照。

use serde_json::{Value, json};

use wem_core::error::AppError;
use wem_protocol::audio::{TranscribeParams, TranscribeResponse};

use super::handler::{decode, mask_api_key, restore_api_keys, to_value};
use crate::DaemonState;

// ─── 分发 ─────────────────────────────────────────────────────

pub(crate) async fn handle(
    method: &str,
    params: &Value,
    state: &DaemonState,
) -> Result<Value, AppError> {
    use wem_protocol::rpc::methods as m;
    // 与其它组一致：dispatch 传全名，臂直接比常量（改名由编译器兜底）
    match method {
        m::AUDIO_TRANSCRIBE => transcribe(params, state).await,
        m::AUDIO_CONFIG_READ => config_read(),
        m::AUDIO_CONFIG_WRITE => config_write(params, state),
        m::AUDIO_STATUS => status(state),
        _ => Err(AppError::MethodNotFound(format!("未知 method: {method}"))),
    }
}

/// 当前生效后端 + 本地模型就绪状态（core 统一接口，与转写同源）
fn status(state: &DaemonState) -> Result<Value, AppError> {
    let cfg = state
        .audio
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    to_value(wem_core::audio::status(&cfg))
}

// ─── transcribe ───────────────────────────────────────────────

async fn transcribe(params: &Value, state: &DaemonState) -> Result<Value, AppError> {
    let p: TranscribeParams = decode(params)?;
    let audio = base64_engine_decode(&p.audio_b64)
        .map_err(|e| AppError::BadRequest(format!("audio_b64 解码失败: {e}")))?;
    let cfg = state
        .audio
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let segments = wem_core::audio::transcribe(&cfg, &audio)
        .await
        .map_err(audio_error)?;
    to_value(TranscribeResponse { segments })
}

/// 领域错误 → RPC 错误映射（类别决定错误码，附操作指引）
fn audio_error(e: wem_protocol::audio::AudioError) -> AppError {
    use wem_protocol::audio::AudioError;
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

/// URL-safe 与标准两种字母表都接受（客户端实现自由）
fn base64_engine_decode(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
    use base64::Engine;
    if let Ok(v) = base64::engine::general_purpose::STANDARD.decode(s) {
        return Ok(v);
    }
    base64::engine::general_purpose::URL_SAFE.decode(s)
}

// ─── 配置读写（表单语义，与 agent.config.* 对齐）──────────────

fn config_read() -> Result<Value, AppError> {
    let mut full = crate::config_file::read_config_value().map_err(AppError::BadRequest)?;
    if let Some(providers) = full
        .get_mut("audio")
        .and_then(|a| a.get_mut("providers"))
        .and_then(|p| p.as_array_mut())
    {
        for p in providers.iter_mut() {
            if let Some(k) = p.get_mut("api_key") {
                mask_api_key(k);
            }
        }
    }
    to_value(json!({ "audio": full.get("audio").cloned().unwrap_or(json!({})) }))
}

/// 只覆盖 audio.providers / audio.default 两个字段，文件其余内容原样保留。
/// api_key 打码值（*** 开头）还原成旧值后原子落盘，同步刷新内存快照
fn config_write(params: &Value, state: &DaemonState) -> Result<Value, AppError> {
    #[derive(serde::Deserialize)]
    struct WriteParams {
        audio: Value,
    }
    let p: WriteParams = decode(params)?;

    let mut full = crate::config_file::read_config_value().map_err(AppError::BadRequest)?;
    if !full.is_object() {
        return Err(AppError::BadRequest("配置文件根必须是 JSON 对象".into()));
    }
    let old_audio = full.get("audio").cloned().unwrap_or(json!({}));
    let mut new_audio = old_audio.clone();
    if let Some(providers) = p.audio.get("providers").cloned() {
        let mut providers = providers;
        if let Some(arr) = providers.as_array_mut() {
            restore_api_keys(arr, &old_audio);
        }
        new_audio["providers"] = providers;
    }
    if let Some(d) = p.audio.get("default") {
        new_audio["default"] = d.clone();
    }
    let Some(object) = full.as_object_mut() else {
        return Err(AppError::Internal("配置根节点不是 JSON 对象".into()));
    };
    object.insert("audio".into(), new_audio);

    crate::config_file::write_config_value(&full).map_err(AppError::BadRequest)?;
    let cfg = crate::config_file::read_config().map_err(AppError::BadRequest)?;
    let count = cfg.audio.providers.len();
    let active = cfg.audio.active().map(|p| p.id.clone());
    state
        .audio
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone_from(&cfg.audio);
    to_value(json!({ "ok": true, "provider_count": count, "active": active }))
}
