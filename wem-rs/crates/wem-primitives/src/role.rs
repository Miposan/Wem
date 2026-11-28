//! 角色 — 发给模型时这条内容算谁的

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 消息角色
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}
