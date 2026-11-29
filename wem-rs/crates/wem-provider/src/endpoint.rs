//! 端点声明 — provider 的输入词汇：协议族、模型条目与端点本身。
//!
//! 配置文件里 [agent].providers 的那一份（形状由前端渲染表单）在 wem-protocol 的
//! settings/provider，daemon 读文件后转成这里的一份。本模块只认「已声明的端点」，
//! 不认识 wem.json、也不认识全局 agent 配置。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

// ─── 协议族 ───────────────────────────────────────────────────

/// Provider 使用的 wire 协议。Wem 多协议（非单协议收敛）。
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

impl WireApi {
    /// 全部变体
    pub const ALL: [WireApi; 3] = [
        WireApi::Chat,
        WireApi::Responses,
        WireApi::AnthropicMessages,
    ];

    /// 线上的名字（= serde 名）。展示层要这个名字，且必须与序列化一致
    pub fn as_str(self) -> &'static str {
        match self {
            WireApi::Chat => "chat",
            WireApi::Responses => "responses",
            WireApi::AnthropicMessages => "anthropic_messages",
        }
    }

    /// 名字 → 变体（表单读回时用）
    pub fn from_str_name(name: &str) -> Option<Self> {
        WireApi::ALL.into_iter().find(|w| w.as_str() == name)
    }
}

// ─── 模型条目（models 列表元素）──────────────────────────────

/// 端点可用模型的配置条目。两种写法（serde untagged）：
/// - 纯字符串（"gpt-4o"）：无能力声明，vision 等能力取默认 false
/// - 对象（{"id":"gpt-4o","vision":true,"ctx":128000}）：带能力声明
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum ModelInfo {
    Id(String),
    Detailed {
        id: String,
        /// 是否支持图片输入（多模态）。false 的模型投影时图片块降级为文字（防 400）
        #[serde(default)]
        vision: bool,
        /// 上下文窗口（token 数）。缺省用全局默认（DEFAULT_MAX_CONTEXT_TOKENS）；
        /// 压缩阈值和截断按它计算——各模型窗口差异大，按模型声明更准
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ctx: Option<u32>,
    },
}

impl ModelInfo {
    pub fn id(&self) -> &str {
        match self {
            ModelInfo::Id(s) => s,
            ModelInfo::Detailed { id, .. } => id,
        }
    }

    pub fn vision(&self) -> bool {
        matches!(self, ModelInfo::Detailed { vision: true, .. })
    }

    /// 声明的上下文窗口（未声明返回 None，用全局默认）
    pub fn context_budget(&self) -> Option<u32> {
        match self {
            ModelInfo::Id(_) => None,
            ModelInfo::Detailed { ctx, .. } => *ctx,
        }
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

// ─── ProviderInfo（纯数据，serde 可序列化）─────────────────────

/// 一个已声明的端点：地址、协议族、鉴权与它的模型清单。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderInfo {
    /// provider id（"glm"/"deepseek"/...），配置与切换命令用
    pub id: String,
    /// 显示名
    pub name: String,
    /// API base URL
    pub base_url: String,
    /// 协议族
    pub wire: WireApi,
    /// 明文 API key（个人本地用方便，优先级高于 env_key）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// API key 的环境变量名（敏感信息不进配置文件）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_key: Option<String>,
    /// 思考强度（"high"/"max" 等；None = 不发参数，用服务端默认）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// 思考模式开关（None = 不发参数，用服务端默认）。
    /// Chat 协议投影为 {"thinking":{"type":"enabled"/"disabled"}}；
    /// Anthropic 协议投影为发/不发 thinking 参数；Responses 协议无开关
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_enabled: Option<bool>,
    /// 思考预算 token（Anthropic 协议 thinking.budget_tokens）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_budget: Option<u32>,
    /// 最大输出 token（局域覆盖全局 max_tokens——不同模型输出上限差异大）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// 采样温度（局域覆盖全局温度）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// 额外静态 HTTP headers
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub http_headers: HashMap<String, String>,
    /// header 值来自环境变量（key = header 名，value = 环境变量名）—— 敏感 header 不进配置
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env_http_headers: HashMap<String, String>,
    /// 该端点可用模型（路由表依据；空 = 模型由用户配置/运行时指定）
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    /// 思考回传用空签名形态（对齐 Pi 的 compat.allowEmptySignature）：
    /// false（默认）时无签名思考块投影成普通文本块（真 Anthropic 拒收无签名
    /// thinking 块）；true 时按 signature:"" 形态保留——适合接受空签名的兼容端点
    #[serde(default)]
    pub allow_empty_signature: bool,
}

impl ProviderInfo {
    /// 空白端点（仅 id）——模型拉取探测等场景的构造基座
    pub fn blank(id: &str) -> Self {
        Self {
            id: id.to_string(),
            name: String::new(),
            base_url: String::new(),
            wire: WireApi::Chat,
            api_key: None,
            env_key: None,
            reasoning_effort: None,
            thinking_enabled: None,
            thinking_budget: None,
            max_tokens: None,
            temperature: None,
            http_headers: HashMap::new(),
            env_http_headers: HashMap::new(),
            models: Vec::new(),
            allow_empty_signature: false,
        }
    }

    /// 该端点全部 vision 模型的 id 集合（normalize 后；构造 Provider 时传入，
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
            && !k.is_empty()
        {
            return Some(k.clone());
        }
        self.env_key
            .as_ref()
            .and_then(|k| std::env::var(k).ok())
            .filter(|v| !v.trim().is_empty())
    }

    /// headers 合并为 HashMap（静态 http_headers + 解析 env_http_headers）。
    /// 供装配合流进 ProviderConfig.http_headers。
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

    /// as_str 与 serde 名必须逐字一致（展示层与配置文件用的是同一个名字）
    #[test]
    fn wire_api_names_match_serde() {
        for w in WireApi::ALL {
            assert_eq!(
                serde_json::to_value(w).unwrap(),
                serde_json::json!(w.as_str()),
                "{w:?}"
            );
            assert_eq!(WireApi::from_str_name(w.as_str()), Some(w));
        }
        assert_eq!(WireApi::from_str_name("nonsense"), None);
    }

    #[test]
    fn model_info_serde_two_forms() {
        let id_only: ModelInfo = serde_json::from_str("\"gpt-4o\"").unwrap();
        assert_eq!(id_only.id(), "gpt-4o");
        assert!(!id_only.vision());
        let full: ModelInfo = serde_json::from_str("{\"id\":\"gpt-4o\",\"vision\":true}").unwrap();
        assert!(full.vision());
        let no_vision: ModelInfo = serde_json::from_str("{\"id\":\"glm-4v\"}").unwrap();
        assert!(!no_vision.vision());
    }

    #[test]
    fn vision_models_ignores_context_suffix() {
        // 声明按 normalize 后形态进集合（[1M] 标注不影响能力判断）
        let mut p = ProviderInfo::blank("x");
        p.models = vec![
            ModelInfo::Detailed {
                id: "gpt-4o[1M]".into(),
                vision: true,
                ctx: None,
            },
            ModelInfo::Id("deepseek-v4-flash".into()),
        ];
        let vision_set = p.vision_models();
        assert!(vision_set.contains("gpt-4o"));
        assert!(!vision_set.contains("gpt-4o[1M]"));
        // 未声明 vision 的模型（纯字符串条目）不进集合
        assert!(!vision_set.contains("deepseek-v4-flash"));
    }

    #[test]
    fn normalize_model_strips_context_suffix() {
        assert_eq!(
            normalize_model("deepseek-v4-flash[1M]"),
            "deepseek-v4-flash"
        );
        assert_eq!(
            normalize_model("claude-sonnet-4-5[200k]"),
            "claude-sonnet-4-5"
        );
        // 无标注的原样返回
        assert_eq!(normalize_model("deepseek-v4-flash"), "deepseek-v4-flash");
    }
}
