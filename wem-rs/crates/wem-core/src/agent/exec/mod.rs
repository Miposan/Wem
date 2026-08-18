//! Exec — 持久进程执行（任务环境化）
//!
//! 给 agent 提供能"活着"的进程：
//! - exec_command 用 PTY/管道起进程，跨工具调用存活
//! - write_stdin 向运行中的进程写输入 / 轮询新输出
//! - background — shell_exec 的 run_in_background 后台任务（完成通知）
//!
//! 模块组织：
//! - manager — ExecManager 进程注册表（AgentLoop 持有，注入 ToolContext）
//! - process — ExecProcess 进程生命周期 + ProcessOutput
//! - child — 跨平台子进程抽象（Unix PTY / Windows 管道）
//! - output_log — 输出缓冲（带容量上限 + 增量读取）
//! - background — 后台任务管理器 + background_task_list 工具

pub mod background;
pub mod child;
pub mod manager;
pub mod output_log;
pub mod process;

pub use background::{BackgroundTaskList, BackgroundTaskManager, TaskDone};
pub use manager::ExecManager;
pub use process::{ExecProcess, ProcessOutput};

#[cfg(test)]
mod tests;
