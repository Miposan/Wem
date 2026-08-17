//! Provider — LLM 接入层
//!
//! 三种实现（wire 协议收敛在此层）：
//! - [`chat_client`] — OpenAI Chat Completions（WireApi::Chat）：glm/kimi/qwen
//! - [`responses_client`] — OpenAI Responses（WireApi::Responses）：deepseek（默认）
//! - [`anthropic_client`] — Anthropic Messages（WireApi::AnthropicMessages）：Claude
//!
//! 共享类型（Message/ContentBlock/StreamEvent/Provider trait）在 [`types`]；
//! 配置 → 实例的装配入口在 [`factory`]（两级配置合流点）。

pub mod anthropic_client;
pub mod chat_client;
pub mod factory;
pub mod responses_client;
pub mod types;

pub use factory::{EndpointProvider, build_from_config};
pub use types::*;
