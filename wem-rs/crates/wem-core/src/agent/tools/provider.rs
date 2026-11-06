//! Tool Provider — 工具来源的安装面。
//!
//! Provider 不直接执行工具，也不绕过权限；它只把一个来源的工具集合装进
//! ToolRegistry。执行仍走 AgentLoop 的统一工具执行链，权限仍走 PermissionEngine。

use super::{ToolOrigin, ToolRegistry};

/// Provider 的身份与当前来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolProviderInfo {
    pub id: String,
    pub origin: ToolOrigin,
}

/// 工具来源安装器。MCP 是第一类外部实现；内置工具暂由 ToolRegistry 构造。
pub trait ToolProvider: Send + Sync {
    fn info(&self) -> ToolProviderInfo;

    /// 将当前发现的工具集合安装进注册表。实现必须按 origin 原子替换。
    fn install(&self, registry: &mut ToolRegistry) -> Result<(), String>;
}
