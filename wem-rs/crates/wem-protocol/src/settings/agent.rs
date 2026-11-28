//! 主 agent 在库里的键。
//!
//! 会话内逻辑 id 恒为 main，那个 id 出线（事件、订阅、花名册都用它），所以住在
//! wire/agent/kind。持久键带上会话前缀，一个库里多个会话的主 agent 各占一行。

/// 主 Agent 的持久键前缀。会话内逻辑 id 仍是 main。
pub const MAIN_AGENT_KEY_PREFIX: &str = "main-";

/// 会话 id 对应的主 Agent 持久键。
pub fn main_agent_key(session_id: &str) -> String {
    format!("{MAIN_AGENT_KEY_PREFIX}{session_id}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn main_agent_key_is_derived_from_session_id() {
        assert_eq!(super::main_agent_key("session-1"), "main-session-1");
    }
}
