//! Provider 装配 —— 配置到客户端实例的构建入口
//!
//! 【职责】读 `wem.json` 的 agent 配置（全局层）+ providers 条目（局域层），
//! 做两级合流（局域优先），按 wire 协议分发出具体客户端实例。
//! provider 定义全在用户配置（无内置表）：providers 未配置时直接报错。
//!
//! 【为什么不放 mod.rs】mod.rs 只放模块声明和 re-export（项目规矩）；
//! 装配是有独立概念的实现逻辑，一概念一文件。
//!
//! 【合流规则】两级配置，局域（ProviderInfo 同名字段）优先于全局（AgentSettings），
//! 全局没配的走代码默认。本文件是 provider 层唯一的合流点。

use std::sync::Arc;

use wem_protocol::provider::RequestOptions;

use super::types::Provider;
use wem_protocol::provider::{ProviderInfo, WireApi};
use super::{anthropic_client, chat_client, responses_client};

/// 端点条目：provider 实例 + 它的配置信息（daemon 展示 / 切换用）
pub type EndpointProvider = (Arc<dyn Provider>, ProviderInfo);

/// 从 AgentSettings 构建全部端点 provider（路由层入口）。
pub fn build_from_config(
    cfg: &crate::config::AgentSettings,
) -> Result<Vec<EndpointProvider>, String> {
    let infos = resolve_infos(cfg)?;

    let mut providers = Vec::new();
    for info in infos {
        let api_key = info.api_key().unwrap_or_default();
        let headers = merge_headers(cfg, &info);
        let endpoint_model = info
            .models
            .first()
            .cloned()
            .unwrap_or_else(|| cfg.default_model.clone());
        let max_tokens = info.max_tokens.unwrap_or(cfg.max_tokens);
        let options = merge_options(cfg, &info);

        let provider: Arc<dyn Provider> = match info.wire {
            WireApi::Chat => Arc::new(chat_client::ChatClient::new(
                api_key, info.base_url.clone(), endpoint_model,
                max_tokens, &headers, info.thinking_field, options,
            )),
            WireApi::Responses => Arc::new(responses_client::ResponsesClient::new(
                api_key, info.base_url.clone(), endpoint_model,
                max_tokens, &headers, options,
            )),
            WireApi::AnthropicMessages => Arc::new(anthropic_client::AnthropicClient::new(
                api_key, info.base_url.clone(), endpoint_model,
                max_tokens, &headers, options,
            )),
        };
        providers.push((provider, info));
    }
    Ok(providers)
}

/// providers 未配置 = 配置缺失（无内置表，端点定义全在 wem.json）
fn resolve_infos(cfg: &crate::config::AgentSettings) -> Result<Vec<ProviderInfo>, String> {
    if cfg.providers.is_empty() {
        return Err(
            "wem.json 未配置 [agent].providers（无内置端点表，需在配置文件定义 provider）".into(),
        );
    }
    Ok(cfg.providers.clone())
}

/// headers 合流：局域 http_headers 先占位，全局 custom_headers 只补缺（同名不覆盖）
fn merge_headers(
    cfg: &crate::config::AgentSettings,
    info: &ProviderInfo,
) -> std::collections::HashMap<String, String> {
    let mut headers = info.headers_hashmap();
    for (k, v) in &cfg.custom_headers {
        headers.entry(k.clone()).or_insert_with(|| v.clone());
    }
    headers
}

/// 请求选项合流：思考类参数局域优先、全局兜底；温度覆盖在请求体内生效
fn merge_options(cfg: &crate::config::AgentSettings, info: &ProviderInfo) -> RequestOptions {
    RequestOptions {
        reasoning_effort: info.reasoning_effort.clone().or_else(|| cfg.reasoning_effort.clone()),
        thinking_enabled: info.thinking_enabled.or(cfg.thinking_enabled),
        thinking_budget: info.thinking_budget.or(cfg.thinking_budget),
        temperature: info.temperature,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> crate::config::AgentSettings {
        crate::config::AgentSettings::default()
    }

    fn deepseek_like() -> ProviderInfo {
        ProviderInfo {
            id: "deepseek".into(),
            name: "DeepSeek".into(),
            base_url: "https://api.deepseek.com".into(),
            wire: WireApi::Responses,
            api_key: None,
            env_key: Some("DEEPSEEK_API_KEY".into()),
            thinking_field: None,
            reasoning_effort: None,
            thinking_enabled: None,
            thinking_budget: None,
            max_tokens: None,
            temperature: None,
            http_headers: Default::default(),
            env_http_headers: Default::default(),
            models: vec!["deepseek-v4-flash".into()],
        }
    }

    #[test]
    fn empty_providers_is_config_error() {
        // 无内置表：providers 空 → 报错（端点定义必须在 wem.json）
        assert!(resolve_infos(&settings()).is_err());
        let mut cfg = settings();
        cfg.providers = vec![deepseek_like()];
        assert_eq!(resolve_infos(&cfg).unwrap().len(), 1);
    }

    #[test]
    fn local_headers_win_over_global() {
        // 同名 header：局域优先，全局只补缺（两级配置原则）
        let mut cfg = settings();
        cfg.custom_headers.insert("X-Sign".into(), "global".into());
        cfg.custom_headers.insert("X-Extra".into(), "yes".into());
        let mut info = deepseek_like();
        info.http_headers.insert("X-Sign".into(), "local".into());

        let headers = merge_headers(&cfg, &info);
        assert_eq!(headers.get("X-Sign").map(String::as_str), Some("local"));
        assert_eq!(headers.get("X-Extra").map(String::as_str), Some("yes"));
    }

    #[test]
    fn options_local_overrides_global() {
        let mut cfg = settings();
        cfg.reasoning_effort = Some("high".into());
        cfg.thinking_budget = Some(2048);
        let mut info = deepseek_like();
        info.reasoning_effort = Some("max".into());

        let o = merge_options(&cfg, &info);
        // 局域有值 → 局域赢
        assert_eq!(o.reasoning_effort.as_deref(), Some("max"));
        // 局域 None → 全局兜底
        assert_eq!(o.thinking_budget, Some(2048));
    }
}
