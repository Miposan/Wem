//! Provider 配置契约 —— 对标 Codex `model-provider-info`
//!
//! 纯数据 + 配置解析（读 API key 环境变量）。内置 provider 表（deepseek/glm/...）
//! 在内核 `wem-core` 的 `agent::provider::provider_info`，这里只放共享的类型定义。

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
    /// OpenAI Responses（`/responses`）—— deepseek 默认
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
}
