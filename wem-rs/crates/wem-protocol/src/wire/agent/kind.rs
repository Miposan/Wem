//! agent 的身份：角色，以及主 agent 的逻辑 id。
//!
//! 两样都出线：快照与花名册里带角色（AgentSnapshot.kind、RosterEntry.kind），
//! 事件、订阅与花名册里带 agent_id（主 agent 恒为 main）。
//! 库里的持久键（main-{session}）不出线，在 settings/agent。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 会话内主 Agent 的逻辑 id。会话里恒有一个，子 agent 由它派发
pub const MAIN_AGENT_ID: &str = "main";

/// agent 角色：一个会话恒有一个 Main（唯一收用户输入、能派发），
/// Sub 由 Main 派发且不能再派（树状不生图，Sub 数值上不会再出现第三态）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Main,
    Sub,
}
