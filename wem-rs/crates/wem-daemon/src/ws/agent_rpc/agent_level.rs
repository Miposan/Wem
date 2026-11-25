//! agent.* 与 folders.*：模型清单与统计、模型配置读写、服务商探测、历史、上下文、文件夹信息。

use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::AppError;
use crate::ws::handler::{mask_api_key, restore_api_keys};
use crate::ws::{WsState, decode, to_value};

/// 从服务商拉取模型列表的探测参数（表单当前值；key 是打码值或新值）
#[derive(Deserialize)]
struct ProbeProvider {
    id: String,
    wire: wem_protocol::agent::provider::WireApi,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
}

/// 已保存的 providers（读 wem.json；读不到按空列表处理）
fn saved_provider_infos() -> Vec<wem_protocol::agent::provider::ProviderInfo> {
    let Ok(cfg) = crate::config_file::read_config_value() else {
        return Vec::new();
    };
    let Some(providers) = cfg.get("agent").and_then(|a| a.get("providers")).cloned() else {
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
    saved: &[wem_protocol::agent::provider::ProviderInfo],
) -> wem_protocol::agent::provider::ProviderInfo {
    let mut info = saved
        .iter()
        .find(|i| i.id == form.id)
        .cloned()
        .unwrap_or_else(|| wem_protocol::agent::provider::ProviderInfo::blank(&form.id));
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

// ─── 分发 ────────────────────────────────────────────────────────

/// agent.* 与 folders.* 的处理。
pub(super) async fn handle_agent(
    method: &str,
    params: &Value,
    state: &WsState,
) -> Result<Value, AppError> {
    let hub = &state.daemon.session_manager;
    match method {
        wem_protocol::rpc::methods::AGENT_MODEL_LIST => to_value(json!({
            "models": hub.list_models(),
            "default_model": hub.default_model(),
        })),
        wem_protocol::rpc::methods::AGENT_STATS => to_value(hub.stats()),
        // 模型配置读（配置界面表单数据源；api_key 打码成 ***尾4，原文不外泄）
        wem_protocol::rpc::methods::AGENT_CONFIG_READ => {
            let mut value =
                crate::config_file::read_config_value().map_err(AppError::BadRequest)?;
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
        // 顺序是先构建 + 应用、再落盘：构建失败时磁盘和运行时都还是旧的，
        // 不会出现「文件已改、内核没换」的分叉；配置错误当场回报给表单
        wem_protocol::rpc::methods::AGENT_CONFIG_WRITE => {
            #[derive(Deserialize)]
            struct WriteParams {
                agent: Value,
            }
            let p: WriteParams = decode(params)?;
            let (_, summary) =
                crate::config_file::edit_section(&state.daemon, "agent", |old, new| {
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
                })
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({
                "ok": true,
                "default_model": summary.default_model,
                "provider_count": summary.provider_count,
            }))
        }
        // 从服务商拉取模型列表（配置界面的「拉取」按钮）：用表单当前地址和
        // 协议探测（所见即所测），key 的打码值还原成已保存真值。拉取成功 =
        // 地址和 key 都配对了（兼作连接测试），失败人话错误带回表单
        wem_protocol::rpc::methods::AGENT_PROVIDER_MODELS => {
            #[derive(Deserialize)]
            struct ProbeParams {
                provider: ProbeProvider,
            }
            let p: ProbeParams = decode(params)?;
            let info = resolve_probe_provider(&p.provider, &saved_provider_infos());
            let models = wem_agent::agent::provider::discovery::fetch_model_list(&info)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "models": models }))
        }
        // daemon 版本（git 短哈希 + dirty 标记）；客户端连接时对比自己的，
        // 不一致说明 daemon 是没重启的旧版
        wem_protocol::rpc::methods::SERVER_INFO => to_value(json!({
            "version": wem_protocol::GIT_VERSION,
            "protocol_version": wem_protocol::jsonrpc::PROTOCOL_VERSION,
        })),
        wem_protocol::rpc::methods::AGENT_HISTORY => {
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
                100
            }
            let p: HistoryParams = decode(params)?;
            let page = hub
                .agent_history(&p.session_id, &p.agent_id, p.cursor.as_deref(), p.limit)
                .await
                .map_err(crate::ws::handler::map_snapshot_error)?;
            to_value(page)
        }
        wem_protocol::rpc::methods::AGENT_CONTEXT => {
            #[derive(Deserialize)]
            struct ContextParams {
                session_id: String,
                agent_id: String,
            }
            let p: ContextParams = decode(params)?;
            let session = hub
                .get_session(&p.session_id)
                .ok_or_else(|| AppError::NotFound(format!("session {}", p.session_id)))?;
            let snapshot = session
                .context_snapshot(&p.agent_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(snapshot)
        }
        // 取消运行中的子 agent
        wem_protocol::rpc::methods::AGENT_CANCEL => {
            #[derive(Deserialize)]
            struct CancelParams {
                session_id: String,
                agent_id: String,
            }
            let p: CancelParams = decode(params)?;
            hub.cancel_sub_agent(&p.session_id, &p.agent_id)
                .await
                .map_err(AppError::BadRequest)?;
            to_value(json!({ "ok": true }))
        }
        // ─── 文件夹聚合（folders.*）与文件夹信息 ────────────────
        wem_protocol::rpc::methods::FOLDERS_LIST => {
            to_value(json!({ "folders": hub.list_folders() }))
        }
        // 文件夹信息（文件夹名 + git 状态）：采集只在内核做一份，客户端展示用
        //（客户端不再自己跑 git——界面里没有业务）
        wem_protocol::rpc::methods::FOLDER_INFO => {
            #[derive(Deserialize)]
            struct FolderParams {
                dir: String,
            }
            let p: FolderParams = decode(params)?;
            let path = std::path::PathBuf::from(&p.dir);
            // git 是子进程调用：挪到阻塞线程，不占 runtime
            let (name, (branch, dirty)) = tokio::task::spawn_blocking(move || {
                (
                    wem_agent::folder::folder_name(&path),
                    wem_agent::folder::git_status(&path),
                )
            })
            .await
            .map_err(|e| AppError::Internal(format!("文件夹信息采集失败: {e}")))?;
            // 用协议类型构造应答：字段名与客户端契约由编译器对齐，不手拼 JSON
            to_value(wem_protocol::folder::FolderInfo {
                name,
                git_branch: branch,
                git_dirty: dirty,
            })
        }
        _ => Err(AppError::MethodNotFound(format!("未知 method: {method}"))),
    }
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
        use wem_protocol::agent::provider::ProviderInfo;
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
