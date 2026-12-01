//! sessions.*：会话的创建、列出、卸载、销毁与模型设置。

use serde::Deserialize;
use serde_json::{Value, json};

use wem_protocol::wire::ack::Ack;
use wem_protocol::wire::agent::session::{CreateSessionRequest, CreatedSession, SessionList};

use super::session::SessionIdParams;
use crate::api::error::AppError;
use crate::api::wire::connection::WsState;
use crate::api::wire::projection::inbound;
use crate::api::wire::projection::outbound::session_summary_view;
use crate::api::wire::reply::{decode, to_value};

/// 会话模型设置（一个概念一个入口：模型与思考档位可一起或单独更新）。
/// model 省略 = 不改；thinking 三态：省略 = 不改、null = 恢复端点默认、
/// "off"/"low"/"medium"/"high" = 设档（非法值当场 BadRequest）。
#[derive(Deserialize)]
struct SetModelParams {
    session_id: String,
    /// 目标 agent：省略 = 主 agent；子 agent 按 id 或派发时给的名字
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    thinking: Option<Option<String>>,
}

/// 双层 Option 反序列化：区分「字段缺失」（外层 None）与「显式 null」
/// （Some(None)）——serde 默认会把两者都坍缩成 None，三态语义就丢了。
fn double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(de).map(Some)
}

#[derive(Deserialize, Default)]
struct ListSessionsParams {
    /// folder 过滤（文件夹目录绝对路径；None/空 = 全部会话）
    #[serde(default)]
    folder: Option<String>,
}

/// sessions.create：建一个会话，交回它的 id
pub(crate) fn create(params: &Value, state: &WsState) -> Result<Value, AppError> {
    let r: CreateSessionRequest = decode(params)?;
    let mut config = inbound::agent_config(r);
    // 会话默认值（wem.json [agent] 启动快照；会话级未显式指定时填）
    {
        let defaults = state
            .daemon
            .agent_defaults
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if config.fallback_model.is_none() {
            config.fallback_model = defaults.fallback_model.clone();
        }
        if config.budget_tokens.is_none() {
            config.budget_tokens = defaults.budget_tokens;
        }
    }
    let id = state
        .daemon
        .session_manager
        .create_session(config)
        .map_err(AppError::Internal)?;
    to_value(CreatedSession { session_id: id })
}

/// sessions.list：会话摘要列表（可按文件夹过滤）
pub(crate) fn list(params: &Value, state: &WsState) -> Result<Value, AppError> {
    // params 允许缺省（null）→ 归一成空对象；坏字段仍报错（不再静默列出全部）
    let empty = json!({});
    let p: ListSessionsParams = decode(if params.is_null() { &empty } else { params })?;
    let folder = p.folder.as_deref().filter(|w| !w.is_empty());
    to_value(SessionList {
        sessions: state
            .daemon
            .session_manager
            .list_session_summaries(folder)
            .iter()
            .map(session_summary_view)
            .collect(),
    })
}

/// sessions.unload：把会话从内存里卸载（历史留在库里）
pub(crate) async fn unload(params: &Value, state: &WsState) -> Result<Value, AppError> {
    let p: SessionIdParams = decode(params)?;
    to_value(Ack {
        ok: state
            .daemon
            .session_manager
            .unload_session(&p.session_id)
            .await,
    })
}

/// sessions.destroy：删掉会话连同它的数据
pub(crate) async fn destroy(params: &Value, state: &WsState) -> Result<Value, AppError> {
    let p: SessionIdParams = decode(params)?;
    to_value(Ack {
        ok: state
            .daemon
            .session_manager
            .destroy_session(&p.session_id)
            .await,
    })
}

/// sessions.set_model：改模型 / 思考档位（会话级与子 agent 级是两个作用对象，
/// 同一条 payload 里不许混着给）
pub(crate) async fn set_model(params: &Value, state: &WsState) -> Result<Value, AppError> {
    let p: SetModelParams = decode(params)?;
    if p.model.is_none() && p.thinking.is_none() {
        return Err(AppError::BadRequest(
            "set_model 需要至少携带 model 或 thinking 之一".into(),
        ));
    }
    // thinking 是会话级档位（主 agent 的下一轮），与「切某个子 agent 的模型」不是同一个
    // 作用对象：同一条 payload 里给两者只会让人以为档位也落到了子 agent 身上——直接拒绝
    if p.thinking.is_some() && p.agent_id.is_some() {
        return Err(AppError::BadRequest(
            "thinking 是会话级档位，不能与 agent_id 同时使用".into(),
        ));
    }
    if let Some(Some(v)) = &p.thinking
        && !matches!(v.as_str(), "off" | "low" | "medium" | "high")
    {
        return Err(AppError::BadRequest(format!(
            "thinking 取值仅限 off/low/medium/high（收到 '{v}'）"
        )));
    }
    if let Some(m) = &p.model {
        state
            .daemon
            .session_manager
            .set_session_model(&p.session_id, p.agent_id.as_deref(), m.clone())
            .await
            .map_err(AppError::BadRequest)?;
    }
    if let Some(t) = p.thinking {
        state
            .daemon
            .session_manager
            .set_session_thinking(&p.session_id, t)
            .await
            .map_err(AppError::BadRequest)?;
    }
    to_value(Ack::DONE)
}

#[cfg(test)]
mod tests {
    use super::SetModelParams;
    use serde_json::json;
    #[test]
    fn set_model_params_distinguishes_null_from_missing() {
        // 缺失 thinking = 不改（外层 None）
        let p: SetModelParams =
            serde_json::from_value(json!({ "session_id": "s", "model": "m" })).unwrap();
        assert_eq!(p.model.as_deref(), Some("m"));
        assert!(p.thinking.is_none());
        assert!(p.agent_id.is_none(), "缺省 agent_id = 主 agent");
        let p: SetModelParams =
            serde_json::from_value(json!({ "session_id": "s", "agent_id": "a1", "model": "m" }))
                .unwrap();
        assert_eq!(p.agent_id.as_deref(), Some("a1"));
        // 显式 null = 恢复默认（Some(None)）——serde 默认会坍缩，double_option 保住三态
        let p: SetModelParams =
            serde_json::from_value(json!({ "session_id": "s", "thinking": null })).unwrap();
        assert_eq!(p.thinking, Some(None));
        // 设档 = Some(Some(档位))
        let p: SetModelParams =
            serde_json::from_value(json!({ "session_id": "s", "thinking": "high" })).unwrap();
        assert_eq!(p.thinking, Some(Some("high".into())));
    }
}
