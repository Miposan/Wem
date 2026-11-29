//! limits — 预算上限：计量里的分母（窗口能装多少 token）。
//!
//! 各路预算（上下文窗口、工具声明、结果截断）都从它派生，数字集中在这里。

use serde::{Deserialize, Serialize};

use crate::agent::identity::AgentKind;

/// 默认上下文预算（模型条目未声明 ctx 时的兜底）。预算属于本次模型路由：
/// 每轮组装前按「模型声明 > 此默认」解析，会话不保存固定预算
pub const DEFAULT_MAX_CONTEXT_TOKENS: u32 = 200_000;

/// 主 Agent 与子 Agent 可使用的上下文额度。
///
/// None 或 0 表示采用当前模型声明的上下文窗口；配置值大于模型窗口时，
/// 实际仍按模型窗口执行。两类 Agent 分别计算自己的有效额度。
///
/// 随 AgentConfig 落进 agents 表，所以字段名是持久形状的一部分。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextLimits {
    pub main_max_tokens: Option<u32>,
    pub sub_agent_max_tokens: Option<u32>,
}

/// 计算一个 Agent 当前 Step 可以使用的上下文额度。
///
/// 模型窗口是硬上限，角色配置只能在上限内收紧。None 或 0
/// 表示不额外限制；配置错误不应制造一个无法工作的零窗口。
pub(crate) fn effective_context_budget(
    kind: AgentKind,
    model_window: Option<u32>,
    limits: &ContextLimits,
) -> u32 {
    let model_window = model_window.unwrap_or(DEFAULT_MAX_CONTEXT_TOKENS);
    let configured = match kind {
        AgentKind::Main => limits.main_max_tokens,
        AgentKind::Sub => limits.sub_agent_max_tokens,
    }
    .filter(|value| *value > 0);

    configured.map_or(model_window, |value| value.min(model_window))
}

#[cfg(test)]
mod tests {
    use super::effective_context_budget;
    use crate::agent::context::ContextLimits;
    use crate::agent::identity::AgentKind;

    #[test]
    fn role_limits_are_independent_and_clamped_to_the_model_window() {
        let limits = ContextLimits {
            main_max_tokens: Some(80_000),
            sub_agent_max_tokens: Some(140_000),
        };

        assert_eq!(
            effective_context_budget(AgentKind::Main, Some(120_000), &limits),
            80_000
        );
        assert_eq!(
            effective_context_budget(AgentKind::Sub, Some(120_000), &limits),
            120_000
        );
    }

    #[test]
    fn unset_or_zero_limits_follow_the_model_window() {
        for limits in [
            ContextLimits::default(),
            ContextLimits {
                main_max_tokens: Some(0),
                sub_agent_max_tokens: Some(0),
            },
        ] {
            assert_eq!(
                effective_context_budget(AgentKind::Main, Some(64_000), &limits),
                64_000
            );
            assert_eq!(
                effective_context_budget(AgentKind::Sub, Some(64_000), &limits),
                64_000
            );
        }
    }

    #[test]
    fn missing_model_window_uses_the_protocol_default() {
        let limits = ContextLimits::default();
        assert_eq!(
            effective_context_budget(AgentKind::Main, None, &limits),
            crate::agent::context::DEFAULT_MAX_CONTEXT_TOKENS
        );
    }
}
