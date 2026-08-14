//! Provider — LLM 接入层
//!
//! 三种实现（wire 协议收敛在此层）：
//! - [`llm_client`] — OpenAI Chat Completions：glm/kimi/qwen
//! - [`responses_client`] — OpenAI Responses：deepseek（默认）
//! - [`anthropic_compatible`] — Anthropic Messages：Claude
//!
//! 共享类型（Message/ContentBlock/StreamEvent/Provider trait）在 [`types`]。

pub mod anthropic_compatible;
pub mod llm_client;
pub mod provider_info;
pub mod responses_client;
pub mod types;

pub use types::*;

use std::sync::Arc;

/// 端点条目：provider 实例 + 它的配置信息（daemon 展示 / 切换用）
pub type EndpointProvider = (Arc<dyn Provider>, provider_info::ProviderInfo);

/// 从 AgentSettings 构建全部端点 provider（路由层入口）。
pub fn build_from_config(
    cfg: &crate::config::AgentSettings,
) -> Result<Vec<EndpointProvider>, String> {
    use provider_info::{ProviderInfo, WireApi};

    let infos: Vec<ProviderInfo> = if cfg.providers.is_empty() {
        let catalog = provider_info::built_in_providers();
        let hit = catalog
            .values()
            .find(|p| p.models.contains(&cfg.default_model))
            .cloned()
            .ok_or_else(|| format!(
                "默认模型 '{}' 不在任何内置 provider 的 models 中；请在 wem.json 配置",
                cfg.default_model
            ))?;
        vec![hit]
    } else {
        cfg.providers.clone()
    };

    let mut providers = Vec::new();
    for info in infos {
        let api_key = info.api_key().unwrap_or_default();
        let mut headers = info.headers_hashmap();
        for (k, v) in &cfg.custom_headers {
            headers.insert(k.clone(), v.clone());
        }
        let endpoint_model = info.models.first().cloned().unwrap_or_else(|| cfg.default_model.clone());
        let provider: Arc<dyn Provider> = match info.wire {
            WireApi::Chat => Arc::new(llm_client::LlmClient::new(
                api_key, info.base_url.clone(), endpoint_model,
                cfg.max_tokens, &headers, info.thinking_field,
            )),
            WireApi::Responses => Arc::new(responses_client::ResponsesClient::new(
                api_key, info.base_url.clone(), endpoint_model,
                cfg.max_tokens, &headers,
            )),
            WireApi::AnthropicMessages => Arc::new(anthropic_compatible::AnthropicProvider::new(
                api_key, info.base_url.clone(), endpoint_model,
                cfg.max_tokens, &headers,
            )),
        };
        providers.push((provider, info));
    }
    Ok(providers)
}
