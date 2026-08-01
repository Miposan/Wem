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
//! 2. 用户配置（wem.toml 的 [providers]）：扩展/覆盖，加任意 OpenAI 兼容 provider

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

// ─── 协议族 ───────────────────────────────────────────────────

/// Provider 使用的 wire 协议。Wem 多协议（非 Codex 的单协议收敛）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireApi {
    /// OpenAI Chat Completions（`/chat/completions`）—— glm/deepseek/kimi/qwen/openrouter/ollama
    Chat,
    /// Anthropic Messages（`/v1/messages`）—— Claude
    AnthropicMessages,
    /// OpenAI Responses（`/responses`）—— 后续
    Responses,
}

// ─── thinking 字段（Wem 特有）─────────────────────────────────

/// 各 provider 思考链的流式字段名。决定 parse_chunk 解析哪个字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingField {
    /// `delta.reasoning_content` —— glm/deepseek/kimi/qwen3
    ReasoningContent,
    /// `delta.thinking` / thinking delta —— Claude
    Thinking,
    /// `delta.reasoning` —— 部分兼容实现别名
    Reasoning,
}

// ─── ProviderInfo（纯数据，serde 可序列化）─────────────────────

/// Provider 定义。对标 Codex `ModelProviderInfo`，裁剪 OpenAI 特有字段（requires_openai_auth 等），
/// 增加 Wem 特有的 `thinking_field`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderInfo {
    /// provider id（"glm"/"deepseek"/...），config 与切换命令用
    pub id: String,
    /// 显示名
    pub name: String,
    /// API base URL
    pub base_url: String,
    /// 协议族
    pub wire: WireApi,
    /// 明文 API key（config 里直接写；个人本地用方便，优先级高于 env_key）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// API key 的环境变量名（不直接存 key，学 Codex `env_key`，敏感信息不进 config）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_key: Option<String>,
    /// thinking 字段名（解析思考链；None 表示该 provider 不解析 thinking）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_field: Option<ThinkingField>,
    /// 额外静态 HTTP headers
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub http_headers: HashMap<String, String>,
    /// header 值来自环境变量（key = header 名，value = 环境变量名）—— 敏感 header 不进 config
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env_http_headers: HashMap<String, String>,
    /// 该端点可用模型（路由表依据；空 = 模型由用户配置/运行时指定）
    #[serde(default)]
    pub models: Vec<String>,
}

impl ProviderInfo {
    /// 读 API key：优先明文 `api_key` 字段，其次 `env_key` 环境变量
    pub fn api_key(&self) -> Option<String> {
        if let Some(k) = &self.api_key {
            if !k.is_empty() {
                return Some(k.clone());
            }
        }
        self.env_key
            .as_ref()
            .and_then(|k| std::env::var(k).ok())
            .filter(|v| !v.trim().is_empty())
    }

    /// headers 合并为 HashMap（静态 http_headers + 解析 env_http_headers）。
    /// 供 LlmClient::new 接收（它收 &HashMap）。
    pub fn headers_hashmap(&self) -> HashMap<String, String> {
        let mut m = self.http_headers.clone();
        for (header, env_var) in &self.env_http_headers {
            if let Ok(val) = std::env::var(env_var)
                && !val.trim().is_empty()
            {
                m.insert(header.clone(), val);
            }
        }
        m
    }

    /// 构建额外 HTTP headers（静态 http_headers + env_http_headers 解析环境变量）
    pub fn build_extra_headers(&self) -> reqwest::header::HeaderMap {
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        let mut headers = HeaderMap::new();
        for (k, v) in &self.http_headers {
            if let (Ok(name), Ok(value)) =
                (HeaderName::try_from(k.as_str()), HeaderValue::from_str(v))
            {
                headers.insert(name, value);
            }
        }
        for (header, env_var) in &self.env_http_headers {
            if let Ok(val) = std::env::var(env_var)
                && !val.trim().is_empty()
                && let (Ok(name), Ok(value)) =
                    (HeaderName::try_from(header.as_str()), HeaderValue::from_str(&val))
            {
                headers.insert(name, value);
            }
        }
        headers
    }
}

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

// ─── 配置合并 + 解析（对标 Codex merge_configured_model_providers）────────

/// 合并用户配置的 provider 到内置表（同名覆盖，新名扩展）。
pub fn merge_configured(
    mut catalog: HashMap<String, ProviderInfo>,
    configured: HashMap<String, ProviderInfo>,
) -> HashMap<String, ProviderInfo> {
    for (k, v) in configured {
        catalog.insert(k, v);
    }
    catalog
}

/// 按 id 解析 provider：内置表 + 用户配置合并后查找。
pub fn resolve(
    id: &str,
    configured: &HashMap<String, ProviderInfo>,
) -> Option<ProviderInfo> {
    let catalog = merge_configured(built_in_providers(), configured.clone());
    catalog.get(id).cloned()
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
    fn merge_overrides_and_extends() {
        let built_in = built_in_providers();
        let orig_base = built_in["glm"].base_url.clone();
        let mut user = HashMap::new();
        // 覆盖 glm 的 base_url（走代理）
        user.insert(
            "glm".into(),
            ProviderInfo {
                id: "glm".into(),
                name: "GLM 代理".into(),
                base_url: "http://my-proxy/v1".into(),
                wire: WireApi::Chat,
                api_key: None,
                env_key: Some("MY_GLM_KEY".into()),
                thinking_field: Some(ThinkingField::ReasoningContent),
                http_headers: HashMap::new(),
                env_http_headers: HashMap::new(),
                models: vec![],
            },
        );
        // 新增自定义 provider
        user.insert(
            "custom".into(),
            ProviderInfo {
                id: "custom".into(),
                name: "自建".into(),
                base_url: "http://x/v1".into(),
                wire: WireApi::Chat,
                api_key: None,
                env_key: None,
                thinking_field: None,
                http_headers: HashMap::new(),
                env_http_headers: HashMap::new(),
                models: vec![],
            },
        );
        let merged = merge_configured(built_in, user);
        assert_eq!(merged["glm"].base_url, "http://my-proxy/v1");
        assert_ne!(merged["glm"].base_url, orig_base);
        assert!(merged.contains_key("custom"));
    }

    #[test]
    fn resolve_finds_built_in() {
        let configured = HashMap::new();
        let glm = resolve("glm", &configured).unwrap();
        assert_eq!(glm.wire, WireApi::Chat);
        // 不存在
        assert!(resolve("nonexistent", &configured).is_none());
    }

    #[test]
    fn build_extra_headers_static() {
        let info = ProviderInfo {
            id: "x".into(),
            name: "x".into(),
            base_url: "x".into(),
            wire: WireApi::Chat,
            api_key: None,
            env_key: None,
            thinking_field: None,
            http_headers: [("X-Test", "val")].into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
            env_http_headers: HashMap::new(),
            models: vec![],
        };
        let h = info.build_extra_headers();
        assert_eq!(h.get("x-test").unwrap(), "val");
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
