//! Exec — 持久进程执行（任务环境化）
//!
//! 给 agent 提供能"活着"的进程：
//! - 持久进程执行器：PTY/管道起进程，跨工具调用存活（shell_exec 的
//!   process_id 参数续读 / 写输入，走的就是它）
//! - background — shell_exec 的 run_in_background 后台任务（完成通知）
//!
//! 模块组织：
//! - manager — ExecManager 进程注册表（AgentLoop 持有，注入 ToolContext）
//! - process — ExecProcess 进程生命周期 + ProcessOutput
//! - child — 跨平台子进程抽象（Unix PTY / Windows 管道）
//! - output_log — 输出缓冲（带容量上限 + 增量读取）
//! - background — 后台任务管理器（登记与通知经 agent::tasks 统一表）

pub mod background;
pub mod child;
pub mod manager;
pub mod output_log;
pub mod process;

pub use background::BackgroundTaskManager;
pub use manager::ExecManager;
pub use process::{ExecProcess, ProcessOutput};

