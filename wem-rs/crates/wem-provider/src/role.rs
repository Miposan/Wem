//! 角色 — 发给模型时这条内容算谁的（内部这一份）
//!
//! 出线那条消息（wem-protocol 的 Message）没有角色：它记的是「谁说的」的来源
//! 标识，角色由 provider 侧按消息种类投影出来。

use serde::{Deserialize, Serialize};

/// 消息角色
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}
