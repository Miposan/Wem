//! Context — 每个 Agent 的上下文域
//!
//! ContextManager 是门面；MessageView 保存有效消息；pipeline 负责有状态与
//! 异步准备；composer 负责纯组装；compact 与 usage 分别处理压缩和计量。
//!
//! 模块组织：
//! - manager — ContextManager 实体、组装请求/产物类型、环境快照比对
//! - message_view — 从持久历史派生的有效消息列表
//! - pipeline — Step 前准备（压缩边界、预算兜底、环境、说明书、工具解析）
//! - composer — 纯组装（出口验证、估算、生成有序环境项和消息）
//! - repeat_results — 重复只读工具结果的折叠（同一工具同一参数结果一致就折成一行）
//! - masking — 压缩第 1 层：热区外的旧工具结果折叠成一行指路（不调模型）
//! - system — system prompt 组装（模板编排归上下文管理域；文案在 prompt）
//! - compact — 压缩（LLM 摘要 + boundary 追加；吸收原 compressor.rs）
//! - background — 后台压缩任务（soft 线触发、与执行重叠、Step 边界应用）
//! - validate — 验证（组装出口产物质检：tool 配对 / 截断修正）
//! - usage — 计量（字符估算 + provider 真实 usage 校准）
//! - environment — 环境采集（git/文档/IDE）+ 初始快照 + 变化 update 注入
//! - project_doc — 项目说明书加载（AGENTS.md 系列）

mod background;
mod compact;
mod composer;
mod entry;
mod environment;
mod limits;
mod manager;
mod masking;
mod message_view;
mod pipeline;
mod project_doc;
mod prompt;
mod repeat_results;
mod system;
mod unit;
mod usage;
mod validate;

pub(crate) use background::{BackgroundCompactJob, schedule_compact};
pub(crate) use entry::ContextEntry;
pub use environment::{EnvironmentSnapshot, collect_environment};
pub(crate) use limits::effective_context_budget;
pub(crate) use manager::EnvironmentDelta;
pub use manager::{AssembleRequest, ContextManager, ModelContext, PreviewRequest};
pub(crate) use prompt::sub_agent_identity_section;
pub(crate) use usage::estimate_tool;
pub use usage::{UsageSnapshot, estimate_tokens};
