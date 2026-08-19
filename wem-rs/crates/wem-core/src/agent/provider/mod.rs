//! Provider — LLM 接入层
//!
//! 三种实现（wire 协议收敛在此层）：
//! - chat_client — OpenAI Chat Completions（WireApi::Chat）：glm/kimi/qwen
//! - responses_client — OpenAI Responses（WireApi::Responses）：deepseek（默认）
//! - anthropic_client — Anthropic Messages（WireApi::AnthropicMessages）：Claude
//!
//! 共享类型（Message/ContentBlock/StreamEvent/Provider trait）在 types；
//! 配置 → 实例的装配入口在 factory（两级配置合流点）。

pub mod anthropic_client;
pub mod chat_client;
pub mod discovery;
pub mod factory;
pub mod responses_client;
#[cfg(test)]
pub mod test_support;
pub mod types;

pub use factory::{EndpointProvider, build_from_config};
// normalize_model 定义在 wem-protocol::provider（模型名规范跟着模型条目定义走），
// re-export 保持 clients 的 super::normalize_model 引用不变
pub use wem_protocol::provider::normalize_model;
pub use types::*;
