//! 账本里 agent 的键约定 — 主 agent 的逻辑 id

/// 会话内主 Agent 的逻辑 id。会话里恒有一个，子 agent 由它派发。
/// 它同时是主 agent 落账本、落日志、订阅事件的键（库里的持久键
/// main-{session} 在 repo::agent_repo）。内核不关心谁是主 agent，
/// 「一个会话一个主 agent、派发归属」是会话域的概念
pub const MAIN_AGENT_ID: &str = "main";
