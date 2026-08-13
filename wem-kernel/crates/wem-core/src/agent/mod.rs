//! Agent — AI Agent 子系统

pub mod provider;
pub mod model_registry;
pub mod exec;
pub mod tools;
pub mod permission;
pub mod prompt;
pub mod context;
pub mod context_fragment;
pub mod session;
pub mod loop_runner;
pub mod tool_executor;
pub mod stats;
pub mod runtime;
pub mod mcp;
pub mod retry;
pub mod hooks;
