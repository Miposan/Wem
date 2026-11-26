//! Background — 后台命令执行体（显式后台与前台等待超时共用）
//!
//! 出生走统一通道（TaskRegistry::spawn）：登记、任务令牌、终态防护、
//! 通知、淘汰都在登记表那边；这里只管执行——起进程、收输出（增量落盘，
//! 运行中即可被 task_output 读到）、在进程结束时向 guard 报终态。
//! 长命令不必阻塞 loop：spawn 后立即返回
//! task_id，完成时进入所属 Session 的通知管线。
//!
//! 四份外部状态各有主人：进程句柄与登记表生命周期的所有者在 manager，
//! 前台交接在 handoff（结果交回前台还是转后台），终态与持久行在 settle，
//! 通知节拍在 notifier，落盘文件与内存尾部在 output。

mod handoff;
mod manager;
mod notifier;
mod output;
mod settle;

pub use handoff::{ForegroundCompletion, ForegroundTask};
pub use manager::BackgroundTaskManager;
