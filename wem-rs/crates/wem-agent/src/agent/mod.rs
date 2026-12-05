//! Agent — 会话层与应用层（内核在 wem-agent-core）
//!
//! 本层只放会话编排与产品化：Session（自足的会话对象：编排/池/审批）、
//! SessionRegistry（集合 + 装配 + 全局资源）、SessionDeps（注入 Session 的
//! 共享依赖）、端点装配（产品配置合流成 ModelRegistry）、消息分类索引。
//! 内核（领域与执行）在 wem-agent-core；这里把它的模块按原路径再导出，
//! daemon / TUI 的引用零改动。

pub mod endpoints;
pub mod folder;
pub mod message_index;
pub mod process;
pub mod sessions;
pub mod settings;

pub mod tasks;
pub mod tools;

// 内核按原路径转出：wem_agent::agent::{context, runtime, tools, ...}
pub use wem_agent_core::agent::{
    AgentKind, AgentRuntime, PendingInteraction, background, config, context, event_stream, events,
    hook, inbox, ledger, permission, prompt_text, question, runtime, tool_source, tool_stats,
};
// daemon / TUI 从这里拿的入口（其余类型的正确入口：crate 内走 sessions:: 全路径，
// 客户端走 wem-protocol）
pub use sessions::{SessionRegistry, SessionRegistryConfig};
