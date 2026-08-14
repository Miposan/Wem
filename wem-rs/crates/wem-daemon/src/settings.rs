//! Settings — 用户设置持久化
//!
//! 将 settings.json 读写到数据目录（数据库同级）。
//! 后端不关心 schema，前端负责校验。后端仅做文件 I/O。

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::Json;
use serde_json::Value;

// ─── 共享状态 ──────────────────────────────────────────────────

#[derive(Clone)]
pub struct SettingsState {
    pub data_dir: PathBuf,
}

// ─── Handler ──────────────────────────────────────────────────

pub async fn get_settings(
    State(state): State<SettingsState>,
) -> Json<Value> {
    Json(read_json_file(&state.data_dir))
}

pub async fn save_settings(
    State(state): State<SettingsState>,
    Json(value): Json<Value>,
) -> Result<Json<Value>, String> {
    write_json_file(&state.data_dir, &value)
        .map_err(|e| format!("Failed to write settings: {}", e))?;
    Ok(Json(value))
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
