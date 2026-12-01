//! Tasks — 统一长任务登记
//!
//! 受管执行单元共用一条控制面：后台命令，以及来源创建的复杂有进度对象。
//! 它们都要回答：登记在哪、跑完谁说话、输出怎么看、怎么停。
//! TaskRegistry 是这几问的唯一答案：Session 私有登记表 + 统一的完成通知
//! 通道（watchers 消费，经 Session::inject_and_start 注入/唤醒）。
//!
//! 执行体只管跑（background 管后台命令的进程与落盘），登记和通知收进来。
//! 子 Agent 本体不在本域（会话域的对话伙伴），但子 Agent 起的后台命令登记在
//! 这里，完成通知回给发起它的子 Agent。

pub mod background;
pub mod output_sources;
pub mod registry;

pub use background::BackgroundExecutor;
pub use registry::{
    Notice, NoticeReceiver, TaskFailureReason, TaskGuard, TaskKind, TaskRecord, TaskRegistry,
    TaskSpawn, TaskStatus, interruption_notice,
};
