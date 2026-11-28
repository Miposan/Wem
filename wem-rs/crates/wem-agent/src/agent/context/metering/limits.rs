//! limits — 预算上限：计量里的分母（窗口能装多少 token）。
//!
//! 各路预算（上下文窗口、工具声明、结果截断）都从它派生，数字集中在这里。

use wem_protocol::settings::ContextLimits;
use wem_protocol::wire::agent::context::DEFAULT_MAX_CONTEXT_TOKENS;
use wem_protocol::wire::agent::kind::AgentKind;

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
    use wem_protocol::settings::ContextLimits;
    use wem_protocol::wire::agent::kind::AgentKind;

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
            wem_protocol::wire::agent::context::DEFAULT_MAX_CONTEXT_TOKENS
        );
    }
}
