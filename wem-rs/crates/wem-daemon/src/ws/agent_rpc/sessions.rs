//! sessions.*：会话的创建、列出、卸载、销毁与模型设置。

use serde::Deserialize;
use serde_json::{Value, json};

use wem_protocol::agent::session::CreateSessionRequest;

use crate::error::AppError;
use crate::ws::{WsState, decode, to_value};

use super::SessionIdParams;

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

// ─── 模型配置读写的辅助 ────────────────────────────────────────

/// sessions.<method>（会话生命周期）
pub(super) async fn handle_sessions(
    method: &str,
    params: &Value,
    state: &WsState,
) -> Result<Value, AppError> {
    let hub = &state.daemon.session_manager;
    match method {
        wem_protocol::rpc::methods::SESSIONS_CREATE => {
            let r: CreateSessionRequest = decode(params)?;
            let mut config: wem_protocol::agent::config::AgentConfig = r.into();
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
            let id = hub.create_session(config).map_err(AppError::Internal)?;
            to_value(json!({ "session_id": id }))
        }
        wem_protocol::rpc::methods::SESSIONS_LIST => {
            // params 允许缺省（null）→ 归一成空对象；坏字段仍报错（不再静默列出全部）
            let empty = serde_json::json!({});
            let p: ListSessionsParams = decode(if params.is_null() { &empty } else { params })?;
            let ws = p.folder.as_deref().filter(|w| !w.is_empty());
            to_value(json!({ "sessions": hub.list_session_summaries(ws) }))
        }
        wem_protocol::rpc::methods::SESSIONS_UNLOAD => {
            let p: SessionIdParams = decode(params)?;
            to_value(json!({ "ok": hub.unload_session(&p.session_id).await }))
        }
        wem_protocol::rpc::methods::SESSIONS_DESTROY => {
            let p: SessionIdParams = decode(params)?;
            to_value(json!({ "ok": hub.destroy_session(&p.session_id).await }))
        }
        wem_protocol::rpc::methods::SESSIONS_SET_MODEL => {
            let p: SetModelParams = decode(params)?;
            if p.model.is_none() && p.thinking.is_none() {
                return Err(AppError::BadRequest(
                    "set_model 需要至少携带 model 或 thinking 之一".into(),
                ));
            }
            // thinking 是会话级档位（主 agent 的下一轮），与「切某个子 agent 的
            // 模型」不是同一个作用对象：同一条 payload 里给两者只会让人以为
            // 档位也落到了子 agent 身上——直接拒绝，省得事后对不上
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
                hub.set_session_model(&p.session_id, p.agent_id.as_deref(), m.clone())
                    .await
                    .map_err(AppError::BadRequest)?;
            }
            if let Some(t) = p.thinking {
                hub.set_session_thinking(&p.session_id, t)
                    .await
                    .map_err(AppError::BadRequest)?;
            }
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::MethodNotFound(format!("未知 method: {method}"))),
    }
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
