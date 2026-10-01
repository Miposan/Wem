//! Tasks — 统一长任务登记（02 阶段七）
//!
//! 长任务有三种：后台命令、持久进程、子 agent。它们起法不同、活法不同，
//! 但都要回答同样的问题：登记在哪、跑完谁说话、输出怎么看、怎么停。
//! TaskRegistry 是这三问的唯一答案：按会话组织的登记表 + 统一的完成通知
//! 通道（watchers 消费，经 Session::inject_and_start 注入/唤醒，带唤醒预算）。
//!
//! 三种任务各自的执行体不动（BackgroundTaskManager 管后台命令的进程和
//! 落盘、ExecManager 管持久进程、Session 管子 agent），登记和通知收进来。

pub mod output_sources;
pub mod registry;

pub use registry::{Notice, TaskGuard, TaskKind, TaskRecord, TaskRegistry, TaskSpawn, TaskStatus};
