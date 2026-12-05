//! Tasks — 后台作业的业务侧：持久登记、读输出与停止入口的实现
//!
//! 框架（登记、终态、通知、输出预算、交接）在 wem-agent-core 的 background；
//! 起进程的执行器在 agent/process。这里只剩两样业务自己的东西：
//! - ledger — background_tasks 表与输出文件清理（内核的 BackgroundLedger 实现）
//! - output_sources — 后台命令怎么读输出（落盘文件续读）、怎么停（取消令牌）

pub mod ledger;
pub mod output_sources;

pub use ledger::TaskLedger;
pub use output_sources::{FileOutput, TokenStop};
