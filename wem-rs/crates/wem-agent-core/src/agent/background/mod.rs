//! Background — 后台作业框架：「管它」在内核，「起它」在业务
//!
//! 后台作业 = 让一个耗时的活离开对话主线，框架盯着它，跑完再叫人。
//! 五件各有主人：registry 登记与查询（终态 CAS、时限看门狗）、settle 五种
//! 终态的公共收尾与持久事实、output 聚合与预算（何时落盘、尾部视图）、
//! notifier 两档通知节拍、handoff 前台转后台的交接。执行器只实现
//! BackgroundExecutor（怎么起、怎么停），实现住业务侧。
//!
//! 三条不变量：
//! - 结束由执行器显式宣布（经 guard 落终态），不从输出流推断——孙进程攥着
//!   管道时 EOF 永不到来，推断会错
//! - 超时由框架判（deadline 在出生说明里），停法由执行器给（停止入口）
//! - 落盘不在内核：输出文件由业务给路径，持久登记与淘汰清理走 BackgroundLedger
//!
//! 收尾前循环问 BackgroundWork（runtime/resources）：本 agent 名下还有没有
//! 没完的活，有就等，没有就收

mod executor;
mod handoff;
mod notifier;
mod output;
mod registry;
mod settle;
mod task;

pub use executor::{BackgroundError, BackgroundExecutor, BackgroundSpec};
pub use handoff::{BackgroundCompletion, BackgroundHandle, BackgroundHandoff, handoff_output};
pub use notifier::BackgroundNotifier;
pub use output::{
    BackgroundOutput, OutputChannel, OutputCleaner, OutputStore, OutputStream, drain_pipe,
    drain_to_end,
};
pub use registry::{BackgroundNotify, BackgroundRegistry};
pub use settle::{
    BackgroundFinalize, BackgroundFinalizer, insert_running, prune_background_tasks, settle_row,
};
pub use settle::{BackgroundLedger, PersistedIdentity, PersistedOutcome};
pub use task::{
    BackgroundDomain, BackgroundFailureReason, BackgroundGuard, BackgroundKind, BackgroundNotice,
    BackgroundNoticeKind, BackgroundOutputSource, BackgroundSpawn, BackgroundStatus,
    BackgroundStop, BackgroundTask, OutputSourceFor,
};
