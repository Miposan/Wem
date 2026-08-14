//! re-export 协议事件类型（定义在 wem-protocol）
//!
//! 内核通过 `crate::agent::session::{AgentEvent, Phase, SessionState}` 使用，
//! 实际类型来自 wem-protocol（客户端/服务端共享的契约）。
//! 注：`Phase::from_loop_phase` 原在此，现移到 loop_runner（依赖内核 LoopPhase）。

pub use wem_protocol::event::{AgentEvent, Phase, SessionState};
