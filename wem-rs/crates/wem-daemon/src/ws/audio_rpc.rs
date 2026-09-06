//! audio.* — 语音识别 RPC（transcribe + 配置读写）
//!
//! transcribe 是统一入口：客户端无感后端是云端 API 还是本地模型
//! （按 provider 的 wire 路由，实现在 wem-core::audio）。
//! config.read/write 与 agent.config.* 同一表单语义：api_key 打码外泄、
//! 写回时打码值还原旧 key，原子落盘后同步刷新内存快照。

use serde_json::{json, Value};

use wem_core::error::AppError;
use wem_protocol::audio::TranscribeParams;

use super::handler::{decode, mask_api_key, restore_api_keys, to_value};
use crate::AgentState;

/// base64 直传的音频上限（语音输入短音频；会议长音频由客户端分段）
const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;

// ─── 分发 ─────────────────────────────────────────────────────

pub async fn handle(method: &str, params: &Value, state: &AgentState) -> Result<Value, AppError> {
    match method {
        "transcribe" => transcribe(params, state).await,
        "config.read" => config_read(),
        "config.write" => config_write(params, state),
        "status" => status(state),
        _ => Err(AppError::BadRequest(format!("未知 audio 方法: {method}"))),
    }
}

/// 当前生效后端 + 本地模型就绪状态（设置界面展示；只查文件不加载模型）
fn status(state: &AgentState) -> Result<Value, AppError> {
    let cfg = state.audio.read().expect("audio 配置锁中毒").clone();
    let active = cfg.active().map(|p| {
        json!({ "id": p.id, "wire": p.wire })
    });
    let local_ready = wem_core::audio::local_model_ready(cfg.local_model_name());
    to_value(json!({
        "active": active,
        "local_ready": local_ready,
        "local_model": cfg.local_model_name(),
    }))
}

// ─── transcribe ───────────────────────────────────────────────

async fn transcribe(params: &Value, state: &AgentState) -> Result<Value, AppError> {
    let p: TranscribeParams = decode(params)?;

    let audio = base64_engine_decode(&p.audio_b64)
        .map_err(|e| AppError::BadRequest(format!("audio_b64 解码失败: {e}")))?;
    if audio.len() > MAX_AUDIO_BYTES {
        return Err(AppError::BadRequest(format!(
            "音频过大（{}MB，上限 {}MB）；长录音请分段转写",
            audio.len() / 1024 / 1024,
            MAX_AUDIO_BYTES / 1024 / 1024,
        )));
    }

    let cfg = state.audio.read().expect("audio 配置锁中毒").clone();
    let provider = cfg
        .active()
        .cloned()
        // 配置里没有任何 provider 且本地模型文件在位时，隐式本地兜底——
        // 「本地是出厂默认」的完整语义：模型放好即开箱即用，零配置
        .or_else(|| implicit_local(&cfg))
        .ok_or_else(|| {
            AppError::BadRequest("未配置语音识别（设置 → 语音，或放置本地模型到数据根 models/asr/）".to_string())
        })?;

    let key = wem_core::audio::resolve_api_key(&provider).ok_or_else(|| {
        AppError::BadRequest(format!(
            "语音识别 provider「{}」缺少 API key（配置 api_key 或 env_key）",
            provider.id
        ))
    })?;

    let mime = p.mime.as_deref().unwrap_or("audio/wav");
    let text = wem_core::audio::transcribe(&provider, &key, &audio, mime, p.language.as_deref())
        .await
        .map_err(AppError::Internal)?;
    to_value(json!({ "text": text }))
}

/// 隐式本地 provider：约定模型名（local_model_name）的文件在位时构造，
/// 与 status 的就绪判定同源——「设置显示就绪」和「转写可用」永不矛盾
fn implicit_local(cfg: &wem_protocol::audio::AudioConfig) -> Option<wem_protocol::audio::AudioProvider> {
    let model = cfg.local_model_name().to_string();
    if !wem_core::audio::local_model_ready(&model) {
        return None;
    }
    Some(wem_protocol::audio::AudioProvider {
        id: "local".to_string(),
        name: None,
        wire: wem_protocol::audio::AudioWire::Local,
        base_url: String::new(),
        api_key: None,
        env_key: None,
        model,
    })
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
fn config_write(params: &Value, state: &AgentState) -> Result<Value, AppError> {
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
    full.as_object_mut()
        .expect("已确认是对象")
        .insert("audio".into(), new_audio);

    crate::config_file::write_config_value(&full).map_err(AppError::BadRequest)?;
    let cfg = crate::config_file::read_config().map_err(AppError::BadRequest)?;
    let count = cfg.audio.providers.len();
    let active = cfg.audio.active().map(|p| p.id.clone());
    state
        .audio
        .write()
        .expect("audio 配置锁中毒")
        .clone_from(&cfg.audio);
    to_value(json!({ "ok": true, "provider_count": count, "active": active }))
}
