//! Agent — AI Agent 子系统
//!
//! 分层：
//! - **LLM 接入**：provider（多协议客户端 + 内置表）/ model_registry（模型路由）
//! - **编排**：loop_runner（Agentic Loop）/ tool_executor（工具执行）/ hub（AgentHub 编排器）
//! - **上下文**：context（ContextManager：组装/压缩/计量三合一）
//! - **能力**：tools（工具 trait + 注册表 + 各实现）/ exec（持久进程）
//! - **基础设施**：permission（权限引擎）/ hooks（生命周期）/ mcp / stats / retry / prompt

pub mod provider;
pub mod model_registry;
pub mod exec;
pub mod tools;
pub mod permission;
pub mod prompt;
pub mod context;
pub mod chat_room;
pub mod loop_runner;
pub mod tool_executor;
pub mod stats;
pub mod hub;
pub mod mcp;
pub mod retry;
pub mod hooks;
