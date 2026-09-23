//! Agent — AI Agent 子系统
//!
//! 对象结构（详见 docs/agent-loop/02-Agent架构概览.md「模块边界」）：
//! - hub — AgentHub：组件装配容器（模型/工具/hooks/统计 + 全局事件总线 + 热重载）
//! - runtime — 执行域：AgentRuntime（实体）+ AgentLoop（循环本体）+ execute_tools（工具执行段）
//! - provider — 模型域：协议适配 + registry（模型路由）+ retry（流式重试）
//! - tools — 工具域：registry + 内置实现 + mcp（外部工具来源）
//! - context — 装配域：组装/压缩/计量 + prompt 文案模板
//! - session — 会话数据侧：Session（账本容器）+ events（事件类型）+ manager（生命周期）
//! - permission — 权限引擎；exec — 子进程与后台任务；hooks / stats — 横切服务

pub mod context;
pub mod exec;
pub mod hooks;
pub mod hub;
pub mod hub_sub;
pub mod permission;
pub mod provider;
pub mod runtime;
pub mod session;
pub mod stats;
pub mod tools;

pub use runtime::{AgentRuntime, PendingApproval};
