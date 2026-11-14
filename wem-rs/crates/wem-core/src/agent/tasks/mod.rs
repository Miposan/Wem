//! Tasks — 统一长任务登记（02 阶段七）
//!
//! 长任务和受管对象共用一条控制面：后台命令、持久进程、子 agent，以及未来
//! App 创建的复杂有进度对象。它们都要回答：登记在哪、跑完谁说话、输出怎么看、怎么停。
//! TaskRegistry 是这三问的唯一答案：Session 私有登记表 + 统一的完成通知
//! 通道（watchers 消费，经 Session::inject_and_start 注入/唤醒，带唤醒预算）。
//!
//! 执行体不动（BackgroundTaskManager 管后台命令的进程和
//! 落盘、ExecManager 管持久进程、Session 管子 agent），登记和通知收进来。

pub mod output_sources;
pub mod registry;

pub use registry::{
    Notice, TaskFailureReason, TaskGuard, TaskKind, TaskProgress, TaskRecord, TaskRegistry,
    TaskSource, TaskSpawn, TaskStatus,
};
