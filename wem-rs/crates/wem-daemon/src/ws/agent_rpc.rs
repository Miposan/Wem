//! chat_rooms.* / chat_room.* / agent.* / projects.* RPC handler —— 聊天室 / 聊天 / 权限 / 模型 / 统计 / 项目聚合
//!
//! 一个 method 一个 arm，参数 struct 就近定义（与 handler 同文件，改协议时不用跨文件跳）。

use serde::Deserialize;
use serde_json::{json, Value};

use wem_core::error::AppError;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::chat_room::{CreateChatRoomRequest, UserContext};

use super::{decode, push_chat, to_value, WsSink, WsState};

// ─── 参数类型 ────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ChatParams {
    chat_room_id: String,
    message: String,
    request_id: Option<String>,
}

#[derive(Deserialize)]
struct ResolvePermissionParams {
    chat_room_id: String,
    decision: ApprovalDecision,
}

#[derive(Deserialize)]
struct ChatRoomIdParams {
    chat_room_id: String,
}

#[derive(Deserialize)]
struct UpdateContextParams {
    chat_room_id: String,
    context: UserContext,
}

#[derive(Deserialize)]
struct SetModelParams {
    chat_room_id: String,
    model: String,
}

#[derive(Deserialize, Default)]
struct ListChatRoomsParams {
    /// workspace 过滤（项目目录绝对路径；None/空 = 全部房间）
    #[serde(default)]
    workspace: Option<String>,
}

// ─── 模型配置读写的辅助（api_key 打码与还原）────────────────────

/// api_key 打码：非空则换成 *** + 尾 4 位（原文不发给任何客户端）
fn mask_api_key(v: &mut Value) {
    if let Some(k) = v.as_str()
        && !k.is_empty() {
        let tail: String = k.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
        *v = Value::String(format!("***{tail}"));
    }
}

/// 从服务商拉取模型列表的探测参数（表单当前值；key 是打码值或新值）
#[derive(Deserialize)]
struct ProbeProvider {
    id: String,
    wire: wem_protocol::provider::WireApi,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
}

/// 已保存的 providers（读 wem.json；读不到按空列表处理）
fn saved_provider_infos() -> Vec<wem_protocol::provider::ProviderInfo> {
    let Ok(cfg) = crate::config_file::read_config_value() else {
        return Vec::new();
    };
    let Some(providers) = cfg
        .get("agent")
        .and_then(|a| a.get("providers"))
        .cloned()
    else {
        return Vec::new();
    };
    serde_json::from_value(providers).unwrap_or_default()
}

/// 表单值 + 已保存基底 → 实际探测用的 ProviderInfo。地址和协议用表单当前值
/// （所见即所测）；key 沿用打码还原语义：*** = 没改动（基底真 key 原样
/// 保留，fetch 时 api_key() 再做环境变量兜底）、空串 = 清除明文、其他 =
/// 新 key；自定义 headers 一律用基底的（表单不管 headers）。
fn resolve_probe_provider(
    form: &ProbeProvider,
    saved: &[wem_protocol::provider::ProviderInfo],
) -> wem_protocol::provider::ProviderInfo {
    let mut info = saved
        .iter()
        .find(|i| i.id == form.id)
        .cloned()
        .unwrap_or_else(|| wem_protocol::provider::ProviderInfo::blank(&form.id));
    info.id = form.id.clone();
    info.base_url = form.base_url.clone();
    info.wire = form.wire;
    match form.api_key.as_deref() {
        Some(k) if wem_protocol::config::is_masked_key(k) => {}
        Some(k) if !k.is_empty() => info.api_key = Some(k.to_string()),
        _ => info.api_key = None,
    }
    info
}

/// 表单传回的 api_key 还原：*** 开头 = 没改（用旧文件里同 id provider 的
/// 原 key，旧文件也没有则移除字段）；空串 = 清除；其他 = 新 key 原样
fn restore_api_keys(new_providers: &mut [Value], old_agent: &Value) {
    let old_list = old_agent.get("providers").and_then(|p| p.as_array());
    for p in new_providers.iter_mut() {
        let Some(id) = p.get("id").and_then(|i| i.as_str()).map(str::to_string) else {
            continue;
        };
        match p.get("api_key").and_then(|k| k.as_str()) {
            Some(k) if wem_protocol::config::is_masked_key(k) => {
                let old_key = old_list
                    .and_then(|arr| {
                        arr.iter().find(|op| op.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
                    })
                    .and_then(|op| op.get("api_key").cloned())
                    .unwrap_or(Value::Null);
                p["api_key"] = old_key;
            }
            Some("") => {
                p["api_key"] = Value::Null;
            }
            _ => {}
        }
    }
}

// ─── 分发 ────────────────────────────────────────────────────────

/// method 总入口（dispatch 已剥掉各命名空间前缀）。
/// agent. 段在本文件处理（模型/统计等 agent 级信息），
/// chat_rooms. / chat_room. 段是房间生命周期与聊天。
pub(super) async fn handle(
    method: &str,
    params: &Value,
    state: &WsState,
    sink: &WsSink,
) -> Result<Value, AppError> {
    // ─── 聊天室生命周期（chat_rooms.*）────────────────────────
    if let Some(m) = method.strip_prefix("chat_rooms.") {
        return handle_chat_rooms(m, params, state).await;
    }
    // ─── 房间内操作（chat_room.*）─────────────────────────────
    if let Some(m) = method.strip_prefix("chat_room.") {
        return handle_chat_room(m, params, state, sink).await;
    }
    // ─── agent 级信息（agent.*：模型/统计/配置）───────────────
    let runtime = &state.agent.runtime;
    match method {
        "agent.model.list" => to_value(json!({ "models": runtime.list_models() })),
        "agent.stats" => to_value(runtime.stats()),
        // 模型配置读（配置界面表单数据源；api_key 打码成 ***尾4，原文不外泄）
        "agent.config.read" => {
            let mut value = crate::config_file::read_config_value().map_err(AppError::BadRequest)?;
            if let Some(providers) = value
                .get_mut("agent")
                .and_then(|a| a.get_mut("providers"))
                .and_then(|p| p.as_array_mut())
            {
                for p in providers.iter_mut() {
                    if let Some(k) = p.get_mut("api_key") {
                        mask_api_key(k);
                    }
                }
            }
            to_value(json!({ "agent": value.get("agent").cloned().unwrap_or(json!({})) }))
        }
        // 模型配置写（表单语义）：只覆盖 providers / default_model / max_tokens
        // 三个字段，文件里其余内容（hooks、mcp_servers 等手写配置）原样保留。
        // api_key 打码值（*** 开头）还原成旧值后原子落盘，主动热重载——
        // 配置错误当场回报给表单，不用等 watcher 防抖
        "agent.config.write" => {
            #[derive(Deserialize)]
            struct WriteParams { agent: Value }
            let p: WriteParams = decode(params)?;
            let mut full = crate::config_file::read_config_value().map_err(AppError::BadRequest)?;
            if !full.is_object() {
                return Err(AppError::BadRequest("配置文件根必须是 JSON 对象".into()));
            }
            let old_agent = full.get("agent").cloned().unwrap_or(json!({}));
            let mut new_agent = old_agent.clone();
            if let Some(providers) = p.agent.get("providers").cloned() {
                let mut providers = providers;
                if let Some(arr) = providers.as_array_mut() {
                    restore_api_keys(arr, &old_agent);
                }
                new_agent["providers"] = providers;
            }
            if let Some(m) = p.agent.get("default_model") {
                new_agent["default_model"] = m.clone();
            }
            if let Some(t) = p.agent.get("max_tokens") {
                new_agent["max_tokens"] = t.clone();
            }
            full.as_object_mut().expect("已确认是对象").insert("agent".into(), new_agent);
            crate::config_file::write_config_value(&full).map_err(AppError::BadRequest)?;
            let cfg = crate::config_file::read_config().map_err(AppError::BadRequest)?;
            let summary = runtime.reload_config(&cfg).map_err(AppError::BadRequest)?;
            crate::config_file::commit_config(cfg);
            to_value(json!({
                "ok": true,
                "default_model": summary.default_model,
                "provider_count": summary.provider_count,
            }))
        }
        // 从服务商拉取模型列表（配置界面的「拉取」按钮）：用表单当前地址和
        // 协议探测（所见即所测），key 的打码值还原成已保存真值。拉取成功 =
        // 地址和 key 都配对了（兼作连接测试），失败人话错误带回表单
        "agent.provider.models" => {
            #[derive(Deserialize)]
            struct ProbeParams { provider: ProbeProvider }
            let p: ProbeParams = decode(params)?;
            let info = resolve_probe_provider(&p.provider, &saved_provider_infos());
            let models = wem_core::agent::provider::discovery::fetch_model_list(&info)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "models": models }))
        }
        // daemon 版本（git 短哈希 + dirty 标记）；客户端连接时对比自己的，
        // 不一致说明 daemon 是没重启的旧版
        "server.info" => to_value(json!({
            "version": wem_protocol::GIT_VERSION,
            "protocol_version": wem_protocol::jsonrpc::PROTOCOL_VERSION,
        })),
        // ─── 项目聚合（projects.*）─────────────────────────────
        "projects.list" => to_value(json!({ "projects": runtime.list_projects() })),
        _ => Err(AppError::BadRequest(format!("未知 method: {method}（METHOD_NOT_FOUND）"))),
    }
}

/// chat_rooms.<method>（房间生命周期）
async fn handle_chat_rooms(
    method: &str,
    params: &Value,
    state: &WsState,
) -> Result<Value, AppError> {
    let runtime = &state.agent.runtime;
    match method {
        "create" => {
            let r: CreateChatRoomRequest = decode(params)?;
            let id = runtime.create_chat_room(r.into());
            to_value(json!({ "chat_room_id": id }))
        }
        "list" => {
            let p: ListChatRoomsParams = decode(params).unwrap_or_default();
            let ws = p.workspace.as_deref().filter(|w| !w.is_empty());
            to_value(json!({ "chat_rooms": runtime.list_chat_room_summaries(ws) }))
        }
        "get" => {
            let p: ChatRoomIdParams = decode(params)?;
            runtime.load_chat_room(&p.chat_room_id);
            let room = runtime
                .get_chat_room(&p.chat_room_id)
                .ok_or_else(|| AppError::NotFound(format!("chat_room {}", p.chat_room_id)))?;
            let r = room.lock().await;
            to_value(json!({ "messages": r.messages }))
        }
        "destroy" => {
            let p: ChatRoomIdParams = decode(params)?;
            to_value(json!({ "ok": runtime.destroy_chat_room(&p.chat_room_id) }))
        }
        "set_model" => {
            let p: SetModelParams = decode(params)?;
            runtime
                .set_chat_room_model(&p.chat_room_id, p.model)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::BadRequest(format!(
            "未知 method: chat_rooms.{method}（METHOD_NOT_FOUND）"
        ))),
    }
}

/// chat_room.<method>（房间内操作：聊天 / 控制）
async fn handle_chat_room(
    method: &str,
    params: &Value,
    state: &WsState,
    sink: &WsSink,
) -> Result<Value, AppError> {
    let runtime = &state.agent.runtime;
    match method {
        "send" => {
            let p: ChatParams = decode(params)?;
            let runtime = runtime.clone();
            let sink = sink.clone();
            tokio::spawn(async move {
                push_chat(runtime, &p.chat_room_id, p.message, p.request_id, sink).await;
            });
            to_value(json!({ "ok": true }))
        }
        // 权限规则快照（/permissions：deny 组在前，组内按来源优先级）
        "permissions" => {
            let p: ChatRoomIdParams = decode(params)?;
            let rules = runtime
                .list_permissions(&p.chat_room_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "rules": rules }))
        }
        // 手动压缩（/compact：与自动压缩同一条管线）
        "compact" => {
            let p: ChatRoomIdParams = decode(params)?;
            runtime
                .force_compact(&p.chat_room_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        "resolve_permission" => {
            let p: ResolvePermissionParams = decode(params)?;
            runtime
                .resolve_permission(&p.chat_room_id, p.decision)
                .await
                .map_err(|e| AppError::Internal(format!("{e:?}")))?;
            to_value(json!({ "ok": true }))
        }
        "abort" => {
            let p: ChatRoomIdParams = decode(params)?;
            runtime.abort_chat_room(&p.chat_room_id).await;
            to_value(json!({ "ok": true }))
        }
        "update_context" => {
            let p: UpdateContextParams = decode(params)?;
            runtime
                .update_user_context(&p.chat_room_id, p.context)
                .await
                .map_err(|e| AppError::Internal(format!("{e:?}")))?;
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::BadRequest(format!(
            "未知 method: chat_room.{method}（METHOD_NOT_FOUND）"
        ))),
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_and_restore_roundtrip() {
        let mut v = json!("sk-abcdef123456");
        mask_api_key(&mut v);
        assert_eq!(v, json!("***3456"));

        let old = json!({ "providers": [ { "id": "p1", "api_key": "sk-real" } ] });

        // 没改（打码值传回）→ 还原成旧 key
        let mut ps = vec![json!({ "id": "p1", "api_key": "***real" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps[0]["api_key"], json!("sk-real"));

        // 清空 → null（改用 env_key）
        let mut ps = vec![json!({ "id": "p1", "api_key": "" })];
        restore_api_keys(&mut ps, &old);
        assert!(ps[0]["api_key"].is_null());

        // 新 key 原样保留
        let mut ps = vec![json!({ "id": "p1", "api_key": "sk-new" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps[0]["api_key"], json!("sk-new"));

        // 旧文件里没有该 provider：打码值 → 移除字段
        let mut ps = vec![json!({ "id": "p2", "api_key": "***xxxx" })];
        restore_api_keys(&mut ps, &old);
        assert!(ps[0]["api_key"].is_null());
    }

    fn probe(id: &str, key: &str) -> ProbeProvider {
        serde_json::from_value(json!({
            "id": id, "wire": "responses",
            "base_url": "https://form.example.com", "api_key": key
        }))
        .unwrap()
    }

    #[test]
    fn resolve_probe_provider_merges_form_and_saved() {
        use wem_protocol::provider::ProviderInfo;
        let saved = vec![ProviderInfo {
            base_url: "https://saved.example.com".into(),
            api_key: Some("sk-real".into()),
            env_key: Some("SOME_KEY".into()),
            ..ProviderInfo::blank("deepseek")
        }];

        // 打码 key（未修改）→ 基底真 key；地址/协议用表单值
        let info = resolve_probe_provider(&probe("deepseek", "***real"), &saved);
        assert_eq!(info.api_key, Some("sk-real".into()));
        assert_eq!(info.env_key, Some("SOME_KEY".into()));
        assert_eq!(info.base_url, "https://form.example.com");

        // 新 key → 明文覆盖（env_key 兜底链保留）
        let info = resolve_probe_provider(&probe("deepseek", "sk-new"), &saved);
        assert_eq!(info.api_key, Some("sk-new".into()));

        // 空串 → 清明文，env_key 兜底仍生效
        let info = resolve_probe_provider(&probe("deepseek", ""), &saved);
        assert_eq!(info.api_key, None);
        assert_eq!(info.env_key, Some("SOME_KEY".into()));

        // 表单里没传 api_key（None）→ 同空串语义
        let mut p = probe("deepseek", "x");
        p.api_key = None;
        let info = resolve_probe_provider(&p, &saved);
        assert_eq!(info.api_key, None);

        // 未保存过的新 provider → 零值基底，key 原样
        let info = resolve_probe_provider(&probe("brand-new", "sk-1"), &saved);
        assert_eq!(info.id, "brand-new");
        assert_eq!(info.api_key, Some("sk-1".into()));
        assert_eq!(info.env_key, None);
    }
}
