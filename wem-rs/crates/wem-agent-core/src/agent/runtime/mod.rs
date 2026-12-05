//! Runtime — 执行域（执行实体 + 循环本体 + 工具执行段）
//!
//! 模块组织：
//! - agent — AgentRuntime（执行实体：主 agent 常驻会话、子 agent 任务级，同型）
//!   + PendingInteraction（审批或提问等待）
//! - resources — ExecutionResources（任务、进程、后台执行与文件追踪）
//! - loop_runner — AgentLoop（一个实例跑一个 loop）+ StepInput / ModelOutput
//!   （一次模型调用的进出边界）
//! - tool_batch — 一批工具调用的整形：PendingToolCall 与批宽，进（名字规范化、
//!   结构校验）出（结果回正、批预算）两头都在这一个文件里
//! - tool_gate — ToolGate（执行门，ToolRunner 的实现：一次工具调用的唯一入口，
//!   权限 → 并发与超时 → 执行 → 审计 四步都在这一个文件里）
//! - error — AgentError 与 panic 隔离出口的文案提取（循环、工具闸门、会话通知层共用）
//!
//! 数据侧账本在 agent::session，上下文组装在 agent::context——本域只管「跑起来」。

pub mod agent;
pub mod checkpoint;
pub mod config;
pub mod error;
mod kind;
pub mod loop_runner;
pub mod resources;
pub mod tool_batch;
pub mod tool_gate;

pub use agent::RuntimeDeps;
pub use agent::{
    AgentRunState, AgentRuntime, ApprovalRequest, Delivered, Delivery, DoneCallback,
    PendingInteraction, PendingMessage, QuestionRequest, RunCompletion, RunHandle, WorkLease,
};
pub use config::AgentConfig;
pub use error::AgentError;
pub use kind::AgentKind;
pub use resources::ExecutionResources;
