//! Settings — 用户设置持久化（settings.json；settings.* 的接口在 api/methods）
//!
//! 后端不关心 schema，前端负责校验。后端仅做文件 I/O（原子写）。

use std::path::{Path, PathBuf};

use serde_json::Value;

// ─── 共享状态 ──────────────────────────────────────────────────

#[derive(Clone)]
pub(crate) struct SettingsState {
    pub data_dir: PathBuf,
}

// ─── 读写 ────────────────────────────────────────────────────

pub(crate) fn get(state: &SettingsState) -> Value {
    read_json_file(&state.data_dir)
}

pub(crate) fn set(state: &SettingsState, value: Value) -> Result<(), String> {
    write_json_file(&state.data_dir, &value).map_err(|e| format!("写入 settings.json 失败: {e}"))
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
    crate::config_file::write_json_atomic(&path, value).map_err(std::io::Error::other)
}
