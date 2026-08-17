//! Provider 配置契约 —— 对标 Codex model-provider-info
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
    /// OpenAI Chat Completions（/chat/completions）—— glm/deepseek/kimi/qwen/openrouter/ollama
    Chat,
    /// Anthropic Messages（/v1/messages）—— Claude
    AnthropicMessages,
    /// OpenAI Responses（/responses）—— deepseek 默认
    Responses,
}

// ─── thinking 字段（Wem 特有）─────────────────────────────────

/// 各 provider 思考链的流式字段名。决定 parse_chunk 解析哪个字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingField {
    /// delta.reasoning_content —— glm/deepseek/kimi/qwen3
    ReasoningContent,
    /// delta.thinking —— Claude 系
    Thinking,
    /// delta.reasoning —— 部分兼容实现的别名
    Reasoning,
}

impl ThinkingField {
    /// 对应的 wire 字段名（配置字符串、流式解析、回传发回三处同名——
    /// 回传规矩总述见 message.rs 头注释「思考链回传规矩」）
    pub fn field_name(&self) -> &'static str {
        match self {
            ThinkingField::ReasoningContent => "reasoning_content",
            ThinkingField::Thinking => "thinking",
            ThinkingField::Reasoning => "reasoning",
        }
    }
}

// ─── 模型条目（models 列表元素）──────────────────────────────

/// 端点可用模型的配置条目。两种写法（serde untagged）：
/// - 纯字符串（"gpt-4o"）：无能力声明，vision 等能力取默认 false
/// - 对象（{"id":"gpt-4o","vision":true}）：带能力声明
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum ModelInfo {
    Id(String),
    Info {
        id: String,
        /// 是否支持图片输入（多模态）。false 的模型投影时图片块降级为文字（防 400）
        #[serde(default)]
        vision: bool,
    },
}

impl ModelInfo {
    pub fn id(&self) -> &str {
        match self {
            ModelInfo::Id(s) => s,
            ModelInfo::Info { id, .. } => id,
        }
    }

    pub fn vision(&self) -> bool {
        matches!(self, ModelInfo::Info { vision: true, .. })
    }
}

/// 规范化模型名：剥离上下文标注后缀（[1M]/[200k] 等，展示约定，API 只认纯名；
/// deepseek Responses 端点带标注直接 400）。三协议统一在请求前剥离，
/// 能力查询同样按剥离后形态比对。
pub fn normalize_model(name: &str) -> String {
    match name.find('[') {
        Some(idx) if name.ends_with(']') => name[..idx].to_string(),
        _ => name.to_string(),
    }
}

// ─── 请求选项（ProviderInfo → 客户端构造参数）─────────────────

/// provider 客户端的请求选项。由 ProviderInfo 的局域字段与 crate::config::AgentSettings
/// 的全局默认合并而来（局域优先），构造 client 时传入——既避免构造函数随配置项膨胀，
/// 又是两级配置的合流点（合并逻辑在 wem-core 的 provider 构造处，见 config.rs 头注释）。
/// 三协议各自决定每个选项的投影方式（无对应字段的协议忽略，见各字段文档）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestOptions {
    /// 思考强度（Chat → reasoning_effort；Responses → reasoning.effort；
    /// Anthropic → output_config.effort）
    pub reasoning_effort: Option<String>,
    /// 思考模式开关（Chat → thinking.type；Anthropic → 发/不发 thinking 参数；
    /// Responses 无开关）
    pub thinking_enabled: Option<bool>,
    /// 思考预算（Anthropic → thinking.budget_tokens；其他协议忽略）
    pub thinking_budget: Option<u32>,
    /// 采样温度覆盖（None = 用调用方传入值，即 agent 层全局温度）
    pub temperature: Option<f32>,
}

// ─── ProviderInfo（纯数据，serde 可序列化）─────────────────────

/// Provider 定义。对标 Codex ModelProviderInfo，裁剪 OpenAI 特有字段（requires_openai_auth 等），
/// 增加 Wem 特有的 thinking_field。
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
    /// API key 的环境变量名（不直接存 key，学 Codex env_key，敏感信息不进 config）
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
    /// Chat 协议投影为 {"thinking":{"type":"enabled"/"disabled"}}（deepseek/glm 格式）；
    /// Anthropic 协议投影为发/不发 thinking 参数；Responses 协议无开关（由 effort 控制）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_enabled: Option<bool>,
    /// 思考预算 token（Anthropic 协议 thinking.budget_tokens；deepseek 端点忽略此值）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_budget: Option<u32>,
    /// 最大输出 token（局域覆盖全局 agent.max_tokens——不同模型输出上限差异大）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// 采样温度（局域覆盖全局 agent.temperature）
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
    pub models: Vec<ModelInfo>,
}

impl ProviderInfo {
    /// 该端点全部 vision 模型的 id 集合（normalize 后；构造 client 时传入，
    /// 投影层据此决定发图还是降级文字）
    pub fn vision_models(&self) -> std::collections::HashSet<String> {
        self.models
            .iter()
            .filter(|m| m.vision())
            .map(|m| normalize_model(m.id()))
            .collect()
    }

    /// 读 API key：优先明文 api_key 字段，其次 env_key 环境变量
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
    /// 供 factory 组装 ClientConfig.headers。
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
#[path = "provider_tests.rs"]
mod provider_tests;
