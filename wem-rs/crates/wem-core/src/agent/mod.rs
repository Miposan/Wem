//! Agent — AI Agent 子系统
//!
//! 对象结构（详见 docs/04-agent-runtime/01-architecture.md「模块边界」）：
//! - sessions — 会话域：Session（自足的会话对象：编排/池/审批）+ SessionManager
//!   （集合 + 装配 + 全局资源）+ ExecContext（注入 Session 的执行资源）+ events（事件类型）
//! - runtime — 执行域：AgentRuntime（实体，主/子同型，持有 RuntimeDeps 自足 run）
//!   + AgentLoop（循环本体）+ execute_tools（工具执行段）
//! - provider — 模型域：协议适配 + registry（模型路由）+ retry（流式重试）
//! - endpoints — 端点装配：产品配置合流成 ModelRegistry（provider 模块的注入口）
//! - tools — 工具域：registry + 内置实现 + mcp（外部工具来源）
//! - context — 装配域：组装/压缩/计量 + prompt 文案模板
//! - permission — 权限引擎；exec — 子进程与后台任务；hooks / stats — 横切服务

pub mod context;
pub mod endpoints;
pub mod tasks;
pub mod exec;
pub mod hooks;
pub mod permission;
pub mod provider;
pub mod runtime;
pub mod sessions;
pub mod stats;
pub mod tools;

pub use runtime::{AgentRuntime, PendingApproval};
// daemon / TUI 从这里拿的入口（其余类型的正确入口：crate 内走 sessions:: 全路径，
// 客户端走 wem-protocol）
pub use sessions::SessionManager;
