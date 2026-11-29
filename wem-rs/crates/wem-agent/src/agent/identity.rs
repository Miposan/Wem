//! agent 的身份：角色，以及主 agent 的逻辑 id。
//!
//! 两样都出线（快照与名册带角色，事件、订阅与名册带 agent_id，主 agent 恒为
//! main），出线的那一份在 wem-protocol 的 wire/agent/kind，由 daemon 投影。
//! 库里的持久键（main-{session}）不出线，在 repo::agent_repo。

/// 会话内主 Agent 的逻辑 id。会话里恒有一个，子 agent 由它派发
pub const MAIN_AGENT_ID: &str = "main";

/// agent 角色：一个会话恒有一个 Main（唯一收用户输入、能派发），
/// Sub 由 Main 派发且不能再派（树状不生图，Sub 数值上不会再出现第三态）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Main,
    Sub,
}
