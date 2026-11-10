//! Context — 每个 Agent 的上下文域
//!
//! ContextManager 是门面；ContextWindow 保存当前工作消息；pipeline 负责
//! 有状态与异步准备；composer 负责纯投影；compact 与 usage 分别处理压缩和计量。
//!
//! 模块组织：
//! - manager — ContextManager 实体、组装请求/产物类型、环境快照比对
//! - window — 内存工作窗口（恢复、追加、清空、压缩折叠）
//! - pipeline — Step 前准备（压缩边界、预算兜底、环境、说明书、工具解析）
//! - composer — 纯组装（出口验证、估算、协议消息投影）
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
mod environment;
mod manager;
mod pipeline;
mod project_doc;
mod prompt;
mod system;
mod usage;
mod validate;
mod window;

pub(crate) use background::{BackgroundCompactJob, schedule_compact};
pub use environment::{EnvironmentSnapshot, collect_environment};
pub(crate) use manager::EnvironmentDelta;
pub use manager::{AssembleRequest, AssembledContext, ContextManager};
pub(crate) use prompt::sub_agent_identity_section;
pub use usage::{UsageSnapshot, estimate_tokens};
