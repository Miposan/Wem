//! ProviderConfig — Provider 的完整构造参数（每个 Turn 开始时解析一次）

use crate::model::endpoint::WireApi;

/// 三个 wire 实现共用的构造参数。
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    /// 协议类型，同时决定使用哪个 Provider 实现
    pub wire: WireApi,
    /// API key（空 = ollama/vLLM 等本地 provider 无鉴权）
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    /// 最大输出 token（两级配置合流后的值）
    pub max_tokens: u32,
    /// 额外 HTTP headers（env 解析后；含 Authorization = 用户接管鉴权）
    pub http_headers: std::collections::HashMap<String, String>,
    /// 采样温度；端点模板未指定时，由 Turn 开始时写入会话温度
    pub temperature: Option<f32>,
    /// 思考强度（Chat → reasoning_effort；Responses → reasoning.effort；
    /// Anthropic → output_config.effort）
    pub reasoning_effort: Option<String>,
    /// 思考模式开关（Chat → thinking.type；Anthropic → 发/不发 thinking；
    /// Responses 无开关）
    pub thinking_enabled: Option<bool>,
    /// 思考预算（Anthropic → thinking.budget_tokens；其他协议忽略）
    pub thinking_budget: Option<u32>,
    /// vision 模型 id 集合（normalize 后；不在集合内的模型投影时图片降级文字）
    pub vision_models: std::collections::HashSet<String>,
    /// 思考回传用空签名形态（对齐 Pi 的 compat.allowEmptySignature）：
    /// false（默认）时无签名思考块投影成普通文本；true 时按 signature:"" 保留
    pub allow_empty_signature: bool,
    /// 非 vision 模型的图片降级文案：业务装配时从 PromptText 取（模型可见的话
    /// 不由内核定）。None 只在不需要图片投影的测试配置里出现
    pub no_vision_text: Option<String>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            wire: WireApi::Chat,
            api_key: String::new(),
            base_url: String::new(),
            model: String::new(),
            max_tokens: 16_384,
            http_headers: Default::default(),
            temperature: None,
            reasoning_effort: None,
            thinking_enabled: None,
            thinking_budget: None,
            vision_models: Default::default(),
            allow_empty_signature: false,
            no_vision_text: None,
        }
    }
}

impl ProviderConfig {
    /// 把会话在 Turn 开始时选定的模型和生成参数写入配置。
    /// 会话未设置 thinking 时沿用端点默认。
    pub fn for_turn(mut self, model: String, temperature: f32, thinking: Option<&str>) -> Self {
        self.model = model;
        if self.temperature.is_none() {
            self.temperature = Some(temperature);
        }
        match thinking {
            Some("off") => {
                self.thinking_enabled = Some(false);
                self.reasoning_effort = None;
            }
            Some(level @ ("low" | "medium" | "high")) => {
                self.thinking_enabled = Some(true);
                self.reasoning_effort = Some(level.to_string());
            }
            _ => {}
        }
        self
    }

    /// 图片降级文案。expect 的理由：真正会投影图片的装配（agent::endpoints）
    /// 必填这一段；缺了就是装配漏了业务文案，宁可当场失败也不发一句空话给模型
    pub(crate) fn no_vision(&self) -> &str {
        self.no_vision_text
            .as_deref()
            .expect("图片降级文案必须由业务装配提供（ProviderConfig.no_vision_text）")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_settings_are_baked_into_provider_config() {
        let config = ProviderConfig {
            reasoning_effort: Some("max".into()),
            thinking_enabled: Some(true),
            thinking_budget: Some(4096),
            ..ProviderConfig::default()
        };

        let off = config.clone().for_turn("glm-5".into(), 0.7, Some("off"));
        assert_eq!(off.model, "glm-5");
        assert_eq!(off.temperature, Some(0.7));
        assert_eq!(off.thinking_enabled, Some(false));
        assert_eq!(off.reasoning_effort, None);
        assert_eq!(off.thinking_budget, Some(4096));

        let high = config.for_turn("glm-5".into(), 0.2, Some("high"));
        assert_eq!(high.thinking_enabled, Some(true));
        assert_eq!(high.reasoning_effort.as_deref(), Some("high"));

        let endpoint_fixed = ProviderConfig {
            temperature: Some(0.4),
            ..ProviderConfig::default()
        }
        .for_turn("glm-5".into(), 0.8, None);
        assert_eq!(endpoint_fixed.temperature, Some(0.4));
    }
}
