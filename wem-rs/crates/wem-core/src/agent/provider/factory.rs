//! Provider 装配 —— 配置到客户端实例的构建入口
//!
//! 【职责】读 wem.json 的 agent 配置（全局层）+ providers 条目（局域层），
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

use super::types::{ClientConfig, Provider};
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
        let endpoint_model = info
            .models
            .first()
            .map(|m| m.id().to_string())
            .unwrap_or_else(|| cfg.default_model.clone());
        // 两级配置合流成端点构造参数（局域优先，见文件头「合流规则」）
        let client_cfg = ClientConfig {
            api_key: info.api_key().unwrap_or_default(),
            base_url: info.base_url.clone(),
            model: endpoint_model,
            max_tokens: info.max_tokens.unwrap_or(cfg.max_tokens),
            headers: merge_headers(cfg, &info),
            options: merge_options(cfg, &info),
            // vision 声明随模型条目（未声明 = 纯文本模型，图片投影降级为文字）
            vision_models: info.vision_models(),
        };

        let provider: Arc<dyn Provider> = match info.wire {
            WireApi::Chat => Arc::new(chat_client::ChatClient::new(
                client_cfg.clone(), info.thinking_field,
            )),
            WireApi::Responses => Arc::new(responses_client::ResponsesClient::new(client_cfg.clone())),
            WireApi::AnthropicMessages => Arc::new(anthropic_client::AnthropicClient::new(client_cfg)),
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
#[path = "factory_tests.rs"]
mod factory_tests;
