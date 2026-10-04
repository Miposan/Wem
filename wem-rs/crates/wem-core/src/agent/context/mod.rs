//! Context — 上下文管理器（组装 / 验证 / 压缩 / 计量；见 docs/04-agent-runtime/02-context-manager.md）
//!
//! 为 agent 服务的特殊实体：每次 agent 行动（loop）前的上下文由它全权处理。
//! 设计蓝图见 docs/04-agent-runtime/02-context-manager.md。
//!
//! 模块组织：
//! - manager — ContextManager 实体 + 组装请求/产物类型 + 环境快照比对（门面方法转发到管线）
//! - pipeline — assemble 组装管线（基底/环境/历史分层 + 预算仲裁）
//! - system — system prompt 组装（模板编排归上下文管理域；文案在 prompt）
//! - compact — 压缩（LLM 摘要 + boundary 追加；吸收原 compressor.rs）
//! - background — 后台压缩任务（v2：soft 线触发、与执行重叠、step 边界应用）
//! - validate — 验证（组装出口产物质检：tool 配对 / 截断修正）
//! - usage — 计量（字符估算 + provider 真实 usage 校准）
//! - environment — 环境采集（git/文档/IDE）+ 初始快照 + 变化 update 注入
//! - project_doc — 项目说明书加载（AGENTS.md 系列；07-behavior 设计四）

mod background;
mod compact;
mod environment;
mod prompt;
mod manager;
mod pipeline;
mod project_doc;
mod system;
mod usage;
mod validate;

pub use environment::{EnvironmentSnapshot, collect_environment};
pub(crate) use background::{schedule_compact, BackgroundCompactJob};
pub use manager::{AssembledContext, AssembleRequest, ContextManager};
pub(crate) use manager::EnvironmentDelta;
pub(crate) use prompt::sub_agent_identity_section;
pub use usage::{UsageSnapshot, estimate_tokens};
