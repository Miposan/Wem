//! Provider 能力与配置 —— 对标 Codex `model-provider-info`，适配 Wem 多协议需求
//!
//! 【与 Codex 的差异】
//! Codex 新版已收敛到单一 `WireApi::Responses`（Chat Completions 已废弃）。
//! Wem 默认同样对齐 Responses（deepseek 官方实测支持 `/responses` 端点），
//! 但保留多协议：国内部分 provider（glm/kimi/qwen）只支持 Chat Completions，
//! Claude 走 Anthropic Messages —— Wem **多协议并存**，wire 差异收敛在 Provider 层，
//! **对上层（AgentLoop/Session/TUI）完全屏蔽**。
//! Chat 的 thinking 需按 provider 解析 `reasoning_content/thinking/reasoning` 字段；
//! Responses 协议则标准化了 reasoning 流式事件（reasoning_text/reasoning_summary_text），无需配置。
//!
//! 【两层定义，学 Codex】
//! 1. 内置表（built_in_providers）：主力 provider 开箱即用
//! 2. 用户配置（wem.json 的 [providers]）：扩展/覆盖，加任意 OpenAI 兼容 provider
//!
//! `ProviderInfo` / `WireApi` / `ThinkingField` 类型已下沉到 `wem-protocol`（配置契约），
//! 这里 re-export 并保留内置 provider 表（内核专属）。

use std::collections::HashMap;

pub use wem_protocol::provider::{ProviderInfo, ThinkingField, WireApi};

// ─── 内置 provider 表（Wem 定位国内，主力内置）─────────────────

/// 内置 provider 表。对标 Codex `built_in_model_providers`（Codex 只内置 4 个 + config 扩展；
/// Wem 内置国内主力 provider 提升开箱体验，同时支持 config 扩展）。
pub fn built_in_providers() -> HashMap<String, ProviderInfo> {
    let mk = |id: &str,
              name: &str,
              base_url: &str,
              wire: WireApi,
              env_key: Option<&str>,
              thinking: Option<ThinkingField>,
              models: &[&str]| {
        (
            id.to_string(),
            ProviderInfo {
                id: id.to_string(),
                name: name.to_string(),
                base_url: base_url.to_string(),
                wire,
                api_key: None,
                env_key: env_key.map(String::from),
                thinking_field: thinking,
                http_headers: HashMap::new(),
                env_http_headers: HashMap::new(),
                models: models.iter().map(|m| m.to_string()).collect(),
            },
        )
    };
    [
        mk(
            "glm",
            "智谱 GLM",
            "https://open.bigmodel.cn/api/paas/v4",
            WireApi::Chat,
            Some("ZHIPU_API_KEY"),
            Some(ThinkingField::ReasoningContent),
            &["glm-4.5", "glm-4.5-air"],
        ),
        mk(
            "deepseek",
            "DeepSeek",
            "https://api.deepseek.com", // 官方端点（/responses 走 Responses 协议，对齐 Codex；也提供 /chat/completions、/anthropic）
            WireApi::Responses,
            Some("DEEPSEEK_API_KEY"),
            None, // Responses 协议经标准 reasoning 事件解析 thinking，无需 thinking_field
            &["deepseek-v4-flash[1M]", "deepseek-chat", "deepseek-reasoner"],
        ),
        mk(
            "kimi",
            "Moonshot Kimi",
            "https://api.moonshot.cn/v1",
            WireApi::Chat,
            Some("MOONSHOT_API_KEY"),
            Some(ThinkingField::ReasoningContent),
            &["kimi-latest", "moonshot-v1-32k"],
        ),
        mk(
            "qwen",
            "通义千问 Qwen",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            WireApi::Chat,
            Some("DASHSCOPE_API_KEY"),
            Some(ThinkingField::ReasoningContent),
            &["qwen-plus", "qwen-max", "qwen-turbo"],
        ),
        mk(
            "openrouter",
            "OpenRouter",
            "https://openrouter.ai/api/v1",
            WireApi::Chat,
            Some("OPENROUTER_API_KEY"),
            None,
            &[], // 聚合路由，模型由用户配置
        ),
        mk(
            "claude",
            "Anthropic Claude",
            "https://api.anthropic.com/v1",
            WireApi::AnthropicMessages,
            Some("ANTHROPIC_API_KEY"),
            Some(ThinkingField::Thinking),
            &["claude-sonnet-4-5", "claude-opus-4-1", "claude-haiku-4-5"],
        ),
        // Ollama 本地：无 key
        mk(
            "ollama",
            "Ollama（本地）",
            "http://localhost:11434/v1",
            WireApi::Chat,
            None,
            None,
            &[], // 本地模型由用户配置（ollama pull 的）
        ),
    ]
    .into_iter()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(id: &str) -> ProviderInfo {
        built_in_providers().get(id).unwrap().clone()
    }

    #[test]
    fn built_in_has_mainland_providers() {
        let cat = built_in_providers();
        for id in ["glm", "deepseek", "kimi", "qwen", "openrouter", "claude", "ollama"] {
            assert!(cat.contains_key(id), "missing built-in provider: {id}");
        }
    }

    #[test]
    fn wire_protocol_correct() {
        // 默认（deepseek）对齐 Codex 走 Responses；国内其它走 Chat；Claude 走 AnthropicMessages
        assert_eq!(p("glm").wire, WireApi::Chat);
        assert_eq!(p("deepseek").wire, WireApi::Responses);
        assert_eq!(p("claude").wire, WireApi::AnthropicMessages);
    }

    #[test]
    fn thinking_field_correct() {
        // 国产 reasoning 模型用 reasoning_content；Claude 用 thinking
        assert_eq!(p("glm").thinking_field, Some(ThinkingField::ReasoningContent));
        assert_eq!(p("kimi").thinking_field, Some(ThinkingField::ReasoningContent));
        assert_eq!(p("claude").thinking_field, Some(ThinkingField::Thinking));
        // deepseek（Responses 协议经标准 reasoning 事件解析）/ openrouter / ollama 不预设 thinking
        assert_eq!(p("deepseek").thinking_field, None);
        assert_eq!(p("openrouter").thinking_field, None);
        assert_eq!(p("ollama").thinking_field, None);
    }

    #[test]
    fn ollama_has_no_env_key() {
        // 本地 provider 不需要 key
        assert!(p("ollama").env_key.is_none());
    }

    #[test]
    fn api_key_reads_env() {
        let info = ProviderInfo {
            id: "x".into(),
            name: "x".into(),
            base_url: "x".into(),
            wire: WireApi::Chat,
            api_key: None,
            env_key: Some("WEM_TEST_KEY_X".into()),
            thinking_field: None,
            http_headers: HashMap::new(),
            env_http_headers: HashMap::new(),
            models: vec![],
        };
        // edition 2024：set_var/remove_var 需 unsafe（修改全局进程状态）
        unsafe {
            std::env::remove_var("WEM_TEST_KEY_X");
        }
        assert!(info.api_key().is_none());
        unsafe {
            std::env::set_var("WEM_TEST_KEY_X", "sk-test");
        }
        assert_eq!(info.api_key().as_deref(), Some("sk-test"));
        unsafe {
            std::env::remove_var("WEM_TEST_KEY_X");
        }
    }
}
