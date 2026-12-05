//! Shell — 平台进程层：在这个平台上起一条命令，以及读它接终端时吐出的流。
//!
//! 两件：
//! - backend — 解释器差异（PowerShell / cmd / POSIX）、命令拼装与改写说明。命令的
//!   解析、权限事实与执行编排在 tools/shell_exec；后台任务起进程也用这里
//! - terminal — 终端流洗成纯文本：PTY 路径分块洗，后台输出进模型前整段洗；
//!   落盘原文不动（人要看原始日志）

mod backend;
mod terminal;

pub use backend::set_shell_override;
pub use backend::{ScriptPlan, ShellBackend};
pub use backend::{build_shell_command, current, current_prompt};
pub use terminal::TerminalCleaner;
