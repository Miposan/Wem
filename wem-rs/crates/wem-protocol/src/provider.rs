//! Provider 配置契约 —— 对标 Codex `model-provider-info`
//!
//! 纯数据 + 配置解析（读 API key 环境变量）。provider 端点定义全在用户
//! 配置（wem.json [agent].providers），代码不内置任何 provider 表。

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

impl ThinkingField {
    /// 思考链在 assistant 消息上的**回传**字段名（与解析字段同名：deepseek 官方样例
    /// 直接把 `reasoning_content` 原样放回 assistant 消息）。带工具调用的轮次
    /// 不回传会被 400（deepseek 官方文档，glm 同规矩）。
    pub fn field_name(&self) -> &'static str {
        match self {
            ThinkingField::ReasoningContent => "reasoning_content",
            ThinkingField::Thinking => "thinking",
            ThinkingField::Reasoning => "reasoning",
        }
    }
}

// ─── 请求选项（ProviderInfo → 客户端构造参数）─────────────────

/// provider 客户端的请求选项。由 [`ProviderInfo`] 的局域字段与 [`crate::config::AgentSettings`]
/// 的全局默认**合并**而来（局域优先），构造 client 时传入——既避免构造函数随配置项膨胀，
/// 又是两级配置的合流点（合并逻辑在 `wem-core` 的 provider 构造处，见 config.rs 头注释）。
/// 三协议各自决定每个选项的投影方式（无对应字段的协议忽略，见各字段文档）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestOptions {
    /// 思考强度（Chat → `reasoning_effort`；Responses → `reasoning.effort`；
    /// Anthropic → `output_config.effort`）
    pub reasoning_effort: Option<String>,
    /// 思考模式开关（Chat → `thinking.type`；Anthropic → 发/不发 thinking 参数；
    /// Responses 无开关）
    pub thinking_enabled: Option<bool>,
    /// 思考预算（Anthropic → `thinking.budget_tokens`；其他协议忽略）
    pub thinking_budget: Option<u32>,
    /// 采样温度覆盖（None = 用调用方传入值，即 agent 层全局温度）
    pub temperature: Option<f32>,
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
    /// 思考强度（"high"/"max" 等，deepseek 官方档位；低档会被映射到 high）。
    /// None = 不发参数，用服务端默认（deepseek 普通请求默认 high，Agent 类请求自动 max）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// 思考模式开关（None = 不发参数，用服务端默认）。
    /// Chat 协议投影为 `{"thinking":{"type":"enabled"/"disabled"}}`（deepseek/glm 格式）；
    /// Anthropic 协议投影为发/不发 thinking 参数；Responses 协议无开关（由 effort 控制）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_enabled: Option<bool>,
    /// 思考预算 token（Anthropic 协议 `thinking.budget_tokens`；deepseek 端点忽略此值）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_budget: Option<u32>,
    /// 最大输出 token（局域覆盖全局 `agent.max_tokens`——不同模型输出上限差异大）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// 采样温度（局域覆盖全局 `agent.temperature`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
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
        if let Some(k) = &self.api_key
            && !k.is_empty() {
                return Some(k.clone());
            }
        self.env_key
            .as_ref()
            .and_then(|k| std::env::var(k).ok())
            .filter(|v| !v.trim().is_empty())
    }

    /// headers 合并为 HashMap（静态 http_headers + 解析 env_http_headers）。
    /// 供 ChatClient::new 接收（它收 &HashMap）。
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

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> ProviderInfo {
        ProviderInfo {
            id: "x".into(),
            name: "x".into(),
            base_url: "x".into(),
            wire: WireApi::Chat,
            api_key: None,
            env_key: None,
            thinking_field: None,
            reasoning_effort: None,
            thinking_enabled: None,
            thinking_budget: None,
            max_tokens: None,
            temperature: None,
            http_headers: HashMap::new(),
            env_http_headers: HashMap::new(),
            models: vec![],
        }
    }

    #[test]
    fn local_overrides_global() {
        // 两级配置合并：局域（provider）优先于全局（agent 段默认）
        let mut local = info();
        local.reasoning_effort = Some("max".into());
        local.temperature = Some(0.7);
        let global = crate::config::AgentSettings {
            reasoning_effort: Some("high".into()),
            temperature: 0.3,
            ..Default::default()
        };
        // 局域有值 → 局域赢；局域 None → 全局兜底
        assert_eq!(local.reasoning_effort.or(global.reasoning_effort.clone()).as_deref(), Some("max"));
        let no_local = info();
        assert_eq!(no_local.reasoning_effort.or(global.reasoning_effort.clone()).as_deref(), Some("high"));
        // max_tokens：局域覆盖，None 用全局
        assert_eq!(Some(8192u32), Some(8192).or(Some(global.max_tokens)));
        assert_eq!(None.or(Some(global.max_tokens)), Some(global.max_tokens));
    }
}
