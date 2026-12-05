//! Hook — 生命周期钩子：在固定的三个时机起用户脚本，拿它的结论收紧这次动作
//!
//! 协议：
//! - stdin 喂完整 payload：{"event", "session_id", "cwd", "tool", "tool_input", "tool_result"?}
//! - 退出码三级：0 = 放行；1 = 给用户看的错误（显示不阻断）；2 = 给模型的阻塞错误
//! - stdout 以 { 开头时尝试 JSON 决策：
//!   {"decision": "block"|"approve"|"ask", "reason", "updatedInput"?, "additionalContext"?}
//!   - block → 同 exit 2（收窄）
//!   - ask → 强制询问（收窄：hook 只能收紧，approve 记录但忽略——不变量）
//!   - additionalContext → 作为附加内容回灌模型
//! - 单 hook 超时（默认 10s，按执行失败处理）——脚本挂死不拖死工具批次；
//!   失败/超时在把关事件上按拒绝、在旁听事件上按放行（判据见 event）
//! - matcher：globset 工具名过滤，spawn 之前完成
//!
//! 模块组织：
//! - event — 三个事件与「哪个事件把关」
//! - config — 单条配置与工具名匹配
//! - decision — 判定与产出：block/approve/ask 的解析、失败时按事件分档
//! - runner — 引擎与执行：按事件分组、起进程、喂 stdin、读退出码与 stdout、超时收尾

mod config;
mod decision;
mod event;
mod runner;

pub use config::HookConfig;
pub use decision::{HookDecision, HookOutcome};
pub use event::HookEvent;
pub use runner::HookEngine;
