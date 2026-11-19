//! 生命周期 Hook 配置契约（对标 Claude Code registeredHooks）
//!
//! 客户端/服务端共享的纯数据定义。Hook 的执行引擎（HookEngine）在内核 wem-core，
//! 这里只放可序列化的配置类型（wem.json 的 [agent] hooks 字段）。

use serde::{Deserialize, Serialize};

/// Hook 事件类型（对标 Claude Code HookEvent）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// 工具执行前（可阻止 / 强制询问）
    PreToolUse,
    /// 工具执行后（stdout 回灌模型——「改完自动检查」通道）
    PostToolUse,
    /// 模型想结束运行（block = 强制继续——测试闸门；连续 3 次 deny 后放行防锁死）
    Stop,
}

impl HookEvent {
    /// 该事件是否把关（结论决定这次调用跑不跑）。
    ///
    /// 只有 PreToolUse 是把关点：hook 失败或超时时按拒绝处理——检查没跑成，
    /// 就证明不了这次调用可放行，放过去等于给挂死的脚本留一个静默绕过口。
    /// 其余事件旁听（回灌检查输出、要求继续），失败或超时按放行处理：它们缺的
    /// 只是附加信息，不改变任何权限结论，不该因此卡死工具批次或运行收尾
    pub fn gates_execution(self) -> bool {
        matches!(self, Self::PreToolUse)
    }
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
