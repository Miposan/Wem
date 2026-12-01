//! 内核事件 — 一个 agent 在运行中产生的过程更新。
//!
//! 两个面：内核这一面是 AgentUpdate（字段用内核自己的类型），客户端那一面是
//! wem-protocol 的 AgentEvent。投影在 daemon（api/wire/stream/projection.rs）：
//! 内核多加一种更新，那边的 match 先编译不过。

mod loop_phase;
mod update;

pub use loop_phase::LoopPhase;
pub use update::AgentUpdate;
pub(crate) use update::tool_call_end_summary;
