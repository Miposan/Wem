//! assembly — 装配：决定这一步发给模型什么。
//!
//! pipeline 是有状态的那半（应用就绪压缩、采环境、装 system、触线压缩），
//! composer 是纯的那半（出口折叠与验证、冻结估算）；system 与 prompt 是
//! system prompt 的编排与文案；environment 与 folder_doc 是灌进 system 的两个
//! 事实来源；repeat_results 是组装期的重复只读结果折叠。消息 → Provider 的
//! 投影在顶层 projection（压缩阶段也用它拼摘要前缀）。

pub(super) mod composer;
pub(super) mod environment;
pub(super) mod folder_doc;
pub(super) mod pipeline;
pub(super) mod prompt;
mod repeat_results;
mod system;

pub(crate) use prompt::{sub_agent_copy_identity_section, sub_agent_identity_section};
