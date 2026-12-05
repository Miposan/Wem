//! Process — 起进程的手艺：后台命令的执行器
//!
//! 框架（wem-agent-core 的 background）管登记、终态、通知、输出预算与交接；
//! 这里只回答「这条命令怎么起、怎么停」：解释器与命令拼装在 commands，
//! 终端流清洗在 terminal，进程句柄与杀进程树在 executor。

pub(crate) mod commands;
mod executor;
mod output_store;
pub(crate) mod terminal;

pub use commands::{
    ShellBackend, build_shell_command, current, current_prompt, set_shell_override,
};
pub use executor::{ProcessExecutor, ProcessPayload, ProcessTask, output_path_for};
pub use output_store::FileOutputStore;
pub use terminal::TerminalCleaner;
