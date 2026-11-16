//! Settings — 用户设置持久化（settings.json，WS RPC settings.get/set）
//!
//! 后端不关心 schema，前端负责校验。后端仅做文件 I/O（原子写）。

use std::path::{Path, PathBuf};

use serde_json::Value;

// ─── 共享状态 ──────────────────────────────────────────────────

#[derive(Clone)]
pub(crate) struct SettingsState {
    pub data_dir: PathBuf,
}

// ─── RPC（WS）─────────────────────────────────────────────────

pub(crate) fn get(state: &SettingsState) -> Value {
    read_json_file(&state.data_dir)
}

pub(crate) fn set(state: &SettingsState, value: Value) -> Result<(), String> {
    write_json_file(&state.data_dir, &value).map_err(|e| format!("写入 settings.json 失败: {e}"))
}

/// settings.<method> 分发（无参数读 / 带参数写）
pub(crate) fn handle(
    method: &str,
    params: &Value,
    state: &SettingsState,
) -> Result<Value, wem_core::error::AppError> {
    use wem_protocol::rpc::methods as m;
    // 与其它组一致：dispatch 传全名，臂直接比常量（改名由编译器兜底）
    match method {
        m::SETTINGS_GET => Ok(get(state)),
        m::SETTINGS_SET => {
            #[derive(serde::Deserialize)]
            struct SetParams {
                settings: Value,
            }
            let p: SetParams = crate::ws::decode(params)?;
            set(state, p.settings).map_err(wem_core::error::AppError::BadRequest)?;
            Ok(serde_json::json!({ "ok": true }))
        }
        _ => Err(wem_core::error::AppError::MethodNotFound(format!(
            "未知 method: {method}"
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
    crate::config_file::write_json_atomic(&path, value).map_err(std::io::Error::other)
}
