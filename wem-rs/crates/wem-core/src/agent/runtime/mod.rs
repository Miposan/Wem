//! Runtime — 执行域（执行实体 + 循环本体 + 工具执行段）
//!
//! 模块组织：
//! - agent — AgentRuntime（执行实体：主 agent 常驻会话、子 agent 任务级，同型）
//!   + PendingInteraction（审批或提问等待）
//! - resources — ExecutionResources（任务、进程、后台执行与文件追踪）
//! - loop_runner — AgentLoop（一个实例跑一个 loop）+ StepInput / ModelOutput /
//!   PendingToolCall（一次模型调用的进出边界）
//! - tool_executor — execute_tools（AgentLoop 的 impl 扩展：权限检查、并发执行、重排）
//!
//! 数据侧账本在 agent::session，上下文组装在 agent::context——本域只管「跑起来」。

pub mod agent;
pub mod checkpoint;
pub mod loop_runner;
pub mod resources;
pub mod stream;
pub mod tool_executor;

pub(crate) use agent::RuntimeDeps;
pub use agent::{
    AgentRuntime, Delivered, Delivery, DeliveryTiming, DoneCallback, PendingApproval,
    PendingInteraction, PendingMessage, PendingQuestion, RunCompletion, RunHandle, WorkLease,
};
pub use resources::ExecutionResources;
pub use stream::AgentEventStream;
