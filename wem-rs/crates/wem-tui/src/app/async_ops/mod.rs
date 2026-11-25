//! 后台命令/结果总线
//!
//! UI 线程只负责把用户动作变成 BackendCommand，不等待 RPC。总线按 lane
//! 调度：同一会话的有序状态变更串行执行，不同会话 / 只读查询可以并发。
//! 每条结果都带请求 id 与会话代次，App 回填时拒绝过期响应。

mod bus;
mod command;
mod execute;
mod inflight;
mod results;

pub(crate) use bus::CommandBus;
pub(crate) use command::{BackendCommand, StopResult};
pub(crate) use inflight::AsyncState;
