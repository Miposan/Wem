//! Context — 每个 Agent 的上下文域
//!
//! 一条单向数据流，三个落点：
//! - assembly — 装配：决定这一步发给模型什么（管线、纯组装、system 与文案、
//!   环境与说明书注入、重复结果折叠）
//! - compaction — 压缩：超线之后怎么缩（工作单元与热区、机械折叠、LLM 摘要、
//!   后台任务）
//! - metering — 计量：用了多少、要不要截断（预算、token 估算、校准）
//!
//! 顶层只放状态与产物形状：manager 是状态所有者（策略、用量状态、压缩状态、
//! 有效消息视图），fold 是它持有的有效消息（MessageFold 折叠器），entry 是组装产物
//! ModelContext 的条目形状，projection 是消息发给 Provider 的形状（装配与
//! 压缩两个阶段共用），view 是出线前的只读视图。
//!
//! 出线（ContextSnapshot / Usage 事件）由 daemon 投影：这里只有内核形状。

mod assembly;
mod compaction;
mod entry;
mod fold;
mod manager;
mod metering;
mod policy;
pub(crate) mod projection;
mod view;

pub(crate) use crate::agent::estimate::{estimate_text_tokens, estimate_tool, tokens_to_chars};
pub(crate) use assembly::ProviderInput;
pub use assembly::{ContextProject, ContextProjector, EnvironmentProbe, EnvironmentSnapshot};
pub use compaction::CompactStatus;
pub use compaction::SummaryRequest;
pub use compaction::transform::{ContextCompactor, ContextTransform};
pub use entry::ContextEntry;
pub use entry::ContextType;
pub use manager::EnvironmentDelta;
pub use manager::UserContext;
pub use manager::{AssembleRequest, ContextManager, ContextPreview, ModelContext, PreviewRequest};
pub use metering::limits::effective_context_budget;
pub use metering::limits::{ContextLimits, DEFAULT_MAX_CONTEXT_TOKENS};
pub use metering::usage::{UsageSample, UsageSamples};
pub use policy::ContextPolicy;
pub use view::{ContextStats, ContextView};
