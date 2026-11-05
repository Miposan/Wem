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
    pub const ALL: [WireApi; 3] = [WireApi::Chat, WireApi::Responses, WireApi::AnthropicMessages];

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
    pub fn context_window(&self) -> Option<u32> {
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

// ─── 生成选项（ProviderInfo → ProviderConfig）────────────────

/// Provider 的生成选项。由 ProviderInfo 的局域字段与 crate::config::AgentSettings
/// 的全局默认合并而来（局域优先），填入 ProviderConfig——既避免构造函数随配置项膨胀，
/// 又是两级配置的合流点（合并逻辑在 wem-core 的 agent::endpoints::build_registry）。
/// 三协议各自决定每个选项的投影方式（无对应字段的协议忽略，见各字段文档）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GenerationOptions {
    /// 思考强度（Chat → reasoning_effort；Responses → reasoning.effort;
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

impl GenerationOptions {
    /// 会话级思考档位 → 生成选项（用户单旋钮到协议字段的唯一映射点）。
    /// "off" → 显式关思考；"low"/"medium"/"high" → effort 档 + 开思考；
    /// 未知值 → 空覆盖（等价没传，容错由调用方校验兜底）。
    pub fn from_thinking(thinking: &str) -> Self {
        match thinking {
            "off" => Self {
                thinking_enabled: Some(false),
                ..Self::default()
            },
            level @ ("low" | "medium" | "high") => Self {
                reasoning_effort: Some(level.to_string()),
                thinking_enabled: Some(true),
                ..Self::default()
            },
            _ => Self::default(),
        }
    }

    /// 端点生成选项 + 会话覆盖 → 实际生成选项（三级配置的 Provider 侧入口）。
    /// None = 无覆盖，直接借用端点结果（零拷贝）。三协议 client 的
    /// stream/complete 入口统一调用，合流逻辑不散进 client。
    pub fn effective<'a>(&'a self, overrides: Option<&Self>) -> std::borrow::Cow<'a, Self> {
        match overrides {
            Some(o) => std::borrow::Cow::Owned(self.clone().with_overrides(o)),
            None => std::borrow::Cow::Borrowed(self),
        }
    }

    /// 会话级覆盖合流进端点结果（三级配置第三级：会话字段优先，None 沿用端点值）。
    /// 供各 client 在 stream/complete 入口统一调用，合流逻辑不进 client。
    /// 例外规则：关思考时 effort 一并清除——Responses 协议 effort 即思考开关，
    /// 残留端点档位会把「off」顶回去。
    pub fn with_overrides(self, session: &Self) -> Self {
        let mut merged = Self {
            reasoning_effort: session
                .reasoning_effort
                .clone()
                .or(self.reasoning_effort),
            thinking_enabled: session.thinking_enabled.or(self.thinking_enabled),
            thinking_budget: session.thinking_budget.or(self.thinking_budget),
            temperature: session.temperature.or(self.temperature),
        };
        if merged.thinking_enabled == Some(false) {
            merged.reasoning_effort = None;
        }
        merged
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
            && !k.is_empty() {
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
        assert_eq!(local.reasoning_effort.or(global.reasoning_effort.clone()).as_deref(), Some("max"));
        let no_local = info();
        assert_eq!(no_local.reasoning_effort.or(global.reasoning_effort.clone()).as_deref(), Some("high"));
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
            ModelInfo::Detailed { id: "gpt-4o[1M]".into(), vision: true, ctx: None },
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
        assert_eq!(normalize_model("deepseek-v4-flash[1M]"), "deepseek-v4-flash");
        assert_eq!(normalize_model("claude-sonnet-4-5[200k]"), "claude-sonnet-4-5");
        // 无标注的原样返回
        assert_eq!(normalize_model("deepseek-v4-flash"), "deepseek-v4-flash");
    }

    #[test]
    fn thinking_knob_maps_to_generation_options() {
        // off = 显式关（effort 清空，不让端点默认 effort 漏进来）
        assert_eq!(
            GenerationOptions::from_thinking("off"),
            GenerationOptions {
                thinking_enabled: Some(false),
                ..GenerationOptions::default()
            }
        );
        // 档位 = effort + 开思考
        assert_eq!(
            GenerationOptions::from_thinking("high"),
            GenerationOptions {
                reasoning_effort: Some("high".into()),
                thinking_enabled: Some(true),
                ..GenerationOptions::default()
            }
        );
        // 未知值 = 空覆盖
        assert_eq!(GenerationOptions::from_thinking("bogus"), GenerationOptions::default());
    }

    #[test]
    fn session_overrides_win_fieldwise() {
        let endpoint = GenerationOptions {
            reasoning_effort: Some("low".into()),
            thinking_enabled: Some(true),
            thinking_budget: Some(4096),
            temperature: Some(0.2),
        };
        // 会话只覆盖 effort：其余沿用端点
        let session = GenerationOptions::from_thinking("high");
        assert_eq!(
            endpoint.clone().with_overrides(&session),
            GenerationOptions {
                reasoning_effort: Some("high".into()),
                thinking_enabled: Some(true),
                thinking_budget: Some(4096),
                temperature: Some(0.2),
            }
        );
        // 会话关思考：开关翻转，端点 effort 被清掉（关了就不该再发 effort）
        let off = GenerationOptions::from_thinking("off");
        let merged = endpoint.with_overrides(&off);
        assert_eq!(merged.thinking_enabled, Some(false));
        assert_eq!(merged.reasoning_effort, None);
    }
}
