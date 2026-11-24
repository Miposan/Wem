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

impl WireApi {
    /// 全部变体（客户端做 ←→ 切换、表单校验用它，别再手抄一份）
    pub const ALL: [WireApi; 3] = [
        WireApi::Chat,
        WireApi::Responses,
        WireApi::AnthropicMessages,
    ];

    /// 线上的名字（= serde 名）。展示层要这个名字，且必须与序列化一致——
    /// 有两处手抄的年代，加了新协议不会有人提醒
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

/// Provider 定义。对标 Codex ModelProviderInfo，裁剪 OpenAI 特有字段（requires_openai_auth 等），
/// 裁剪到当前用得到的字段。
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
    /// 思考回传用空签名形态（对齐 Pi 的 compat.allowEmptySignature）：
    /// false（默认）时，无签名的思考块投影成普通文本块（真 Anthropic 拒收
    /// 无签名 thinking 块）；true 时按 signature:"" 形态保留——适合接受
    /// 空签名的兼容端点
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

    /// `as_str` 与 serde 名必须逐字一致（展示层与线上协议用的是同一个名字）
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

    fn info() -> ProviderInfo {
        ProviderInfo {
            id: "x".into(),
            name: "x".into(),
            base_url: "x".into(),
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
            models: vec![],
            allow_empty_signature: false,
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
        assert_eq!(
            local
                .reasoning_effort
                .or(global.reasoning_effort.clone())
                .as_deref(),
            Some("max")
        );
        let no_local = info();
        assert_eq!(
            no_local
                .reasoning_effort
                .or(global.reasoning_effort.clone())
                .as_deref(),
            Some("high")
        );
        // max_tokens：局域覆盖，None 用全局
        assert_eq!(Some(8192u32), Some(8192).or(Some(global.max_tokens)));
        assert_eq!(None.or(Some(global.max_tokens)), Some(global.max_tokens));
    }

    #[test]
    fn model_info_serde_two_forms() {
        // 纯字符串条目（无能力声明）
        let id_only: ModelInfo = serde_json::from_str("\"gpt-4o\"").unwrap();
        assert_eq!(id_only.id(), "gpt-4o");
        assert!(!id_only.vision());
        // 对象条目（vision 声明）
        let full: ModelInfo = serde_json::from_str("{\"id\":\"gpt-4o\",\"vision\":true}").unwrap();
        assert!(full.vision());
        // 对象缺 vision 字段 → 默认 false
        let no_vision: ModelInfo = serde_json::from_str("{\"id\":\"glm-4v\"}").unwrap();
        assert!(!no_vision.vision());
    }

    #[test]
    fn vision_models_ignores_context_suffix() {
        // 声明按 normalize 后形态进集合（[1M] 标注不影响能力判断）
        let mut p = info();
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
