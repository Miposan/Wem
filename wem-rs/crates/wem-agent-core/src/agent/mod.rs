//! Agent Core — 内核的对象结构（领域 + 执行）
//!
//! - runtime — 执行域：AgentRuntime（实体，主/子同型，持有 RuntimeDeps 自足 run）
//!   + AgentLoop（循环本体）+ execute_tools（工具执行段）+ ExecutionResources
//! - tools — 工具平台：声明面、登记表、执行门用的上下文、编辑守卫与编辑快照、
//!   结果配对；具体工具与 mcp 客户端在 wem-agent
//! - context — 装配域：组装/压缩/计量
//! - events — 内核事件：一条更新 AgentUpdate + 循环阶段；出线形状由 daemon 投影
//! - permission — 权限引擎；tool_stats — 工具调用统计
//! - ledger / question — 共用件：账本消息与写入形状、提问的一问一答
//! - tool_source — 工具来源的身份（builtin: / mcp:）
//! - time — 时间戳字符串
//! - context::assembly::probe — 环境探针接口（实现住业务）
//! - background — 后台作业框架：登记、终态、输出预算、通知、交接；起与停在业务
//! - hook — 生命周期钩子：在固定时机起用户脚本，拿结论收紧动作
//! - event_stream — 单个 agent 的实时事件流（EventSink 的实现）
//!
//! 会话层与应用层（sessions / settings / endpoints / message_index）在 wem-agent。

pub mod background;
pub mod config;
pub mod context;
pub(crate) mod estimate;
pub mod event_stream;
pub mod events;
pub mod hook;
pub mod inbox;
mod kind;
pub mod ledger;
pub mod permission;
pub use kind::AgentKind;
pub mod prompt_text;
pub mod question;
pub mod runtime;
pub mod time;
pub mod tool_source;
pub mod tool_stats;
pub mod tools;

pub use runtime::{AgentRuntime, PendingInteraction};
