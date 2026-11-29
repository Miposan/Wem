//! settings.*：用户设置的读写。落盘、原子写与「后端不校验 schema」的语义在
//! crate::config::settings，这里只解参数、交结果。

use serde_json::Value;

use wem_protocol::wire::ack::Ack;

use crate::api::error::AppError;
use crate::api::wire::reply::{decode, to_value};
use crate::config::settings::SettingsState;

/// settings.get：整份设置原样交回（schema 由前端负责）
pub(crate) fn get(state: &SettingsState) -> Result<Value, AppError> {
    Ok(crate::config::settings::get(state))
}

/// settings.set：整份替换，原子落盘
pub(crate) fn set(params: &Value, state: &SettingsState) -> Result<Value, AppError> {
    #[derive(serde::Deserialize)]
    struct SetParams {
        settings: Value,
    }
    let p: SetParams = decode(params)?;
    crate::config::settings::set(state, p.settings).map_err(AppError::BadRequest)?;
    to_value(Ack::DONE)
}
