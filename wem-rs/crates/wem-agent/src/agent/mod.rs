//! Agent — AI Agent 子系统
//!
//! 对象结构：
//! - sessions — 会话域：Session（自足的会话对象：编排/池/审批）+ SessionRegistry
//!   （集合 + 装配 + 全局资源）+ SessionDeps（注入 Session 的共享依赖）
//! - runtime — 执行域：AgentRuntime（实体，主/子同型，持有 RuntimeDeps 自足 run）
//!   + AgentLoop（循环本体）+ execute_tools（工具执行段）+ ExecutionResources
//! - endpoints — 端点装配：产品配置合流成 ModelRegistry（wem-provider 的注入口）
//! - tools — 工具域：registry + 内置实现 + mcp（外部工具来源）
//! - context — 装配域：组装/压缩/计量 + prompt 文案模板
//! - events — 内核事件：一条更新 AgentUpdate + 循环阶段；出线形状由 daemon 投影
//! - permission — 权限引擎；hooks / stats — 横切服务
//! - estimate / ledger / question / snapshots / source_id — 共用件：文本估算、
//!   账本消息与写入形状、提问的一问一答、编辑快照存储、来源标识，几层都用，
//!   谁也不属于
//! - message_index — 从账本消息列表派生的分类索引

pub mod context;
pub mod endpoints;
pub(crate) mod estimate;
pub mod event_stream;
pub mod events;
pub mod hooks;
pub mod identity;
pub mod inbox;
pub mod ledger;
pub mod message_index;
pub mod permission;
pub mod question;
pub mod runtime;
pub mod sessions;
pub mod settings;
pub mod shell;
pub mod snapshots;
pub(crate) mod source_id;
pub mod stats;
pub mod tasks;
pub mod tools;

pub use runtime::{AgentRuntime, PendingInteraction};
// daemon / TUI 从这里拿的入口（其余类型的正确入口：crate 内走 sessions:: 全路径，
// 客户端走 wem-protocol）
pub use sessions::{SessionRegistry, SessionRegistryConfig};
