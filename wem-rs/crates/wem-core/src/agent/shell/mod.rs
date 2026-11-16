//! Shell — 命令执行域
//!
//! 工具面只保留 `shell_exec` 一个模型入口；这里把启动参数、解释器差异、
//! 权限事实和执行编排分开，避免 tools/shell_ops.rs 继续长成横向大文件。

mod backend;
mod executor;
mod facts;
mod invocation;

pub use backend::set_shell_override;
pub(crate) use backend::{build_shell_command, current, current_prompt};
pub(crate) use executor::execute_invocation;
pub(crate) use facts::command_target;
pub(crate) use invocation::{ShellExecArgs, ShellInvocation, parse_invocation};
