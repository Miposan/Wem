//! 生命周期 Hook 配置契约（对标 Claude Code `registeredHooks`）
//!
//! 客户端/服务端共享的纯数据定义。Hook 的执行引擎（`HookEngine`）在内核 `wem-core`，
//! 这里只放可序列化的配置类型（`wem.json` 的 `[agent] hooks` 字段）。

use serde::{Deserialize, Serialize};

/// Hook 事件类型（对标 Claude Code `HookEvent`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// 工具执行前（可阻止 / 批准跳过权限）
    PreToolUse,
    /// 工具执行后
    PostToolUse,
}

/// 单条 Hook 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookConfig {
    pub event: HookEvent,
    /// 要执行的命令（stdin 收 JSON payload）
    pub command: String,
    /// 工具名匹配（PreToolUse/PostToolUse 用，如 "shell_exec"、"file_*"），None = 全部
    #[serde(default)]
    pub matcher: Option<String>,
}
