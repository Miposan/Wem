//! 发送者 — 一条账本消息是谁发出的（内部这一份）
//!
//! 出线的另一份同名（wem-protocol 的 sender），由 daemon 投影过来。形状必须
//! 一致：界面按它区分「谁在说」，不因内核怎么存而变。

use serde::{Deserialize, Serialize};

/// 消息发出者。
///
/// 标准发送者使用稳定短名；来源、工具、子 Agent 和插件使用带命名空间的
/// 自定义 id，例如 source:shell、tool:mcp/github、agent:sub-123。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageSender(String);

impl MessageSender {
    pub const USER: &'static str = "user";
    pub const ASSISTANT: &'static str = "assistant";
    pub const SYSTEM: &'static str = "system";
    pub const ENVIRONMENT: &'static str = "environment";
    pub const HOOK: &'static str = "hook";
    pub const TOOL: &'static str = "tool";

    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn source(id: impl AsRef<str>) -> Self {
        Self(format!("source:{}", id.as_ref()))
    }

    pub fn tool(id: impl AsRef<str>) -> Self {
        Self(format!("tool:{}", id.as_ref()))
    }

    pub fn agent(id: impl AsRef<str>) -> Self {
        Self(format!("agent:{}", id.as_ref()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for MessageSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for MessageSender {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for MessageSender {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}
