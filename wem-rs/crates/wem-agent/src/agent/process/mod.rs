//! Process — 起进程的手艺：后台命令的执行器
//!
//! 框架（wem-agent-core 的 background）管登记、终态、通知、输出预算与交接；
//! 这里只回答「这条命令怎么起、怎么停」：解释器与命令拼装走 shell，
//! 进程句柄、管道读取、杀进程树在这里。实现 core 的 BackgroundExecutor

mod executor;
mod output_store;

pub use executor::{ProcessExecutor, ProcessPayload, ProcessTask, output_path_for};
pub use output_store::FileOutputStore;
