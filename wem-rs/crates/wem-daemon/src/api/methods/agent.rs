//! agent.*：模型清单与统计、模型配置读写、服务商探测、历史与上下文、取消子 agent。

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use wem_protocol::wire::ack::Ack;
use wem_protocol::wire::agent::config::{AgentConfigSummary, AgentSection};
use wem_protocol::wire::agent::mcp::McpStatus;
use wem_protocol::wire::agent::model::{ModelList, ProviderModels};

use super::secrets::{mask_secrets, restore_api_keys, restore_mcp_secrets};
use crate::api::error::{AppError, map_snapshot_error};
use crate::api::wire::connection::WsState;
use crate::api::wire::projection::{context_view, history_page_view, stats_view};
use crate::api::wire::reply::{decode, to_value};

/// 从服务商拉取模型列表的探测参数（表单当前值；key 是打码值或新值）
#[derive(Deserialize)]
struct ProbeProvider {
    id: String,
    wire: wem_protocol::settings::WireApi,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
}

/// 表单值 + 已保存基底 → 实际探测用的 ProviderInfo。地址和协议用表单当前值
/// （所见即所测）；key 沿用打码还原语义：*** = 没改动（基底真 key 原样
/// 保留，fetch 时 api_key() 再做环境变量兜底）、空串 = 清除明文、其他 =
/// 新 key；自定义 headers 一律用基底的（表单不管 headers）。
fn resolve_probe_provider(
    form: &ProbeProvider,
    saved: &[wem_protocol::settings::ProviderInfo],
) -> wem_provider::ProviderInfo {
    let mut info = saved
        .iter()
        .find(|i| i.id == form.id)
        .map(crate::config::kernel::provider)
        .unwrap_or_else(|| wem_provider::ProviderInfo::blank(&form.id));
    info.id = form.id.clone();
    info.base_url = form.base_url.clone();
    info.wire = crate::config::kernel::wire_api(form.wire);
    match form.api_key.as_deref() {
        Some(k) if crate::config::validate::is_masked_key(k) => {}
        Some(k) if !k.is_empty() => info.api_key = Some(k.to_string()),
        _ => info.api_key = None,
    }
    info
}

/// agent.cancel：取消运行中的子 agent
pub(crate) async fn cancel(params: &Value, state: &WsState) -> Result<Value, AppError> {
    #[derive(Deserialize)]
    struct CancelParams {
        session_id: String,
        agent_id: String,
    }
    let p: CancelParams = decode(params)?;
    state
        .daemon
        .session_manager
        .cancel_sub_agent(&p.session_id, &p.agent_id)
        .await
        .map_err(AppError::BadRequest)?;
    to_value(Ack::DONE)
}

/// agent.context：某个 agent 的上下文占用快照
pub(crate) async fn context(params: &Value, state: &WsState) -> Result<Value, AppError> {
    #[derive(Deserialize)]
    struct ContextParams {
        session_id: String,
        agent_id: String,
    }
    let p: ContextParams = decode(params)?;
    let session = state
        .daemon
        .session_manager
        .get_session(&p.session_id)
        .ok_or_else(|| AppError::NotFound(format!("session {}", p.session_id)))?;
    let view = session
        .context_view(&p.agent_id)
        .await
        .map_err(AppError::BadRequest)?;
    to_value(context_view(&view, &p.session_id, &p.agent_id))
}

/// agent.history：某个 agent 的历史消息（游标分页）
pub(crate) async fn history(params: &Value, state: &WsState) -> Result<Value, AppError> {
    #[derive(Deserialize)]
    struct HistoryParams {
        session_id: String,
        agent_id: String,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default = "default_history_limit")]
        limit: usize,
    }
    fn default_history_limit() -> usize {
        crate::api::DEFAULT_HISTORY_LIMIT as usize
    }
    let p: HistoryParams = decode(params)?;
    let page = state
        .daemon
        .session_manager
        .agent_history(&p.session_id, &p.agent_id, p.cursor.as_deref(), p.limit)
        .await
        .map_err(map_snapshot_error)?;
    to_value(history_page_view(&page))
}

/// agent.model.list：可路由的模型名与默认模型
pub(crate) fn model_list(state: &WsState) -> Result<Value, AppError> {
    let hub = &state.daemon.session_manager;
    to_value(ModelList {
        models: hub.list_models(),
        default_model: hub.default_model(),
    })
}

/// agent.stats：这一程的累计统计
pub(crate) fn stats(state: &WsState) -> Result<Value, AppError> {
    to_value(stats_view(&state.daemon.session_manager.stats()))
}

/// agent.config.read：模型配置表单数据源。密钥（provider 的 api_key 与 MCP 的
/// env / headers 值）一律打码成 ***尾4，原文不外泄
pub(crate) fn config_read() -> Result<Value, AppError> {
    let mut value = crate::config::file::read_config_value().map_err(AppError::BadRequest)?;
    if let Some(agent) = value.get_mut("agent") {
        mask_secrets(agent);
    }
    to_value(AgentSection {
        agent: value.get("agent").cloned().unwrap_or(json!({})),
    })
}

/// agent.config.write：表单语义，只覆盖 providers / default_model / max_tokens
/// 与 mcp_servers 四个字段，文件里其余内容（hooks、手写注释等）原样保留。
/// 打码值一律先还原成旧真值（provider 按 id、MCP 按 server 名 + 键名）；
/// mcp_servers 再按接口形状校验（名字、形态、url、头名、env 名），非法输入在落盘
/// 前退回。顺序是先构建 + 应用、再落盘：构建失败时磁盘和运行时都还是旧的，
/// 不会出现「文件已改、内核没换」的分叉；配置错误当场回报给表单
pub(crate) async fn config_write(params: &Value, state: &WsState) -> Result<Value, AppError> {
    #[derive(Deserialize)]
    struct WriteParams {
        agent: Value,
    }
    let p: WriteParams = decode(params)?;
    let (_, summary) = crate::config::commit::edit_section(&state.daemon, "agent", |old, new| {
        if let Some(providers) = p.agent.get("providers").cloned() {
            let mut providers = providers;
            if let Some(arr) = providers.as_array_mut() {
                restore_api_keys(arr, old);
            }
            new["providers"] = providers;
        }
        if let Some(m) = p.agent.get("default_model") {
            new["default_model"] = m.clone();
        }
        if let Some(t) = p.agent.get("max_tokens") {
            new["max_tokens"] = t.clone();
        }
        if let Some(servers) = p.agent.get("mcp_servers") {
            let mut servers = servers.clone();
            restore_mcp_secrets(&mut servers, old)?;
            crate::config::commit::set_mcp_servers(new, &servers)?;
        }
        Ok(())
    })
    .map_err(AppError::BadRequest)?;
    to_value(AgentConfigSummary {
        ok: true,
        default_model: summary.default_model,
        provider_count: summary.provider_count,
    })
}

/// agent.mcp.status：MCP 来源最近一次没连上的原因（键是 server 名，不是来源 id）。
/// 设置界面用它说明「这个源为什么不可用」；source_get 读的是同一份事实，
/// 只是那里按来源 id 列目录
pub(crate) fn mcp_status(state: &WsState) -> Result<Value, AppError> {
    let failures = state
        .daemon
        .session_manager
        .tool_registry()
        .source_failures()
        .into_iter()
        .map(|(source, reason)| (source.local_name().to_string(), reason))
        .collect::<BTreeMap<_, _>>();
    to_value(McpStatus { failures })
}

/// agent.provider.models：从服务商拉取模型列表（配置界面的「拉取」按钮）。用表单
/// 当前地址和协议探测（所见即所测），key 的打码值还原成已保存真值。拉取成功 =
/// 地址和 key 都配对了（兼作连接测试），失败人话错误带回表单
pub(crate) async fn provider_models(params: &Value) -> Result<Value, AppError> {
    #[derive(Deserialize)]
    struct ProbeParams {
        provider: ProbeProvider,
    }
    let p: ProbeParams = decode(params)?;
    let info = resolve_probe_provider(&p.provider, &crate::config::file::load().agent.providers);
    let models = wem_provider::discovery::fetch_model_list(&info)
        .await
        .map_err(AppError::BadRequest)?;
    to_value(ProviderModels { models })
}

#[cfg(test)]
mod tests {
    use super::{ProbeProvider, resolve_probe_provider};
    use serde_json::json;
    fn probe(id: &str, key: &str) -> ProbeProvider {
        serde_json::from_value(json!({
            "id": id, "wire": "responses",
            "base_url": "https://form.example.com", "api_key": key
        }))
        .unwrap()
    }

    #[test]
    fn resolve_probe_provider_merges_form_and_saved() {
        // 基底就是配置文件里的那条端点声明（形状归 wem-protocol）
        use wem_protocol::settings::ProviderInfo;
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
