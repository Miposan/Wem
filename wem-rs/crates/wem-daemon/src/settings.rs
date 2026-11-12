//! Settings — 用户设置持久化（settings.json，WS RPC settings.get/set）
//!
//! 后端不关心 schema，前端负责校验。后端仅做文件 I/O（原子写）。

use std::path::{Path, PathBuf};

use serde_json::Value;

// ─── 共享状态 ──────────────────────────────────────────────────

#[derive(Clone)]
pub struct SettingsState {
    pub data_dir: PathBuf,
}

// ─── RPC（WS）─────────────────────────────────────────────────

pub fn get(state: &SettingsState) -> Value {
    read_json_file(&state.data_dir)
}

pub fn set(state: &SettingsState, value: Value) -> Result<(), String> {
    write_json_file(&state.data_dir, &value).map_err(|e| format!("写入 settings.json 失败: {e}"))
}

/// settings.<method> 分发（无参数读 / 带参数写）
pub fn handle(
    method: &str,
    params: &Value,
    state: &SettingsState,
) -> Result<Value, wem_core::error::AppError> {
    match method {
        "get" => Ok(get(state)),
        "set" => {
            #[derive(serde::Deserialize)]
            struct SetParams {
                settings: Value,
            }
            let p: SetParams = serde_json::from_value(params.clone())
                .map_err(|e| wem_core::error::AppError::BadRequest(format!("参数错误: {e}")))?;
            set(state, p.settings).map_err(wem_core::error::AppError::BadRequest)?;
            Ok(serde_json::json!({ "ok": true }))
        }
        _ => Err(wem_core::error::AppError::BadRequest(format!(
            "未知 method: settings.{method}"
        ))),
    }
}

// ─── 文件 I/O ────────────────────────────────────────────────

const FILENAME: &str = "settings.json";

fn read_json_file(dir: &Path) -> Value {
    let path = dir.join(FILENAME);
    match std::fs::read_to_string(&path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or(Value::Object(Default::default())),
        Err(_) => Value::Object(Default::default()),
    }
}

fn write_json_file(dir: &Path, value: &Value) -> std::io::Result<()> {
    let path = dir.join(FILENAME);
    let temp_path = dir.join("settings.json.tmp");
    let content = serde_json::to_string_pretty(value)?;
    std::fs::write(&temp_path, content)?;
    std::fs::rename(&temp_path, &path)?;
    Ok(())
}
