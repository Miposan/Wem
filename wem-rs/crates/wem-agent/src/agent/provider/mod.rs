//! Provider — LLM 接入层
//!
//! 三种实现（wire 协议收敛在此层）：
//! - chat_client — OpenAI Chat Completions（WireApi::Chat）：glm/kimi/qwen
//! - responses_client — OpenAI Responses（WireApi::Responses）：deepseek（默认）
//! - anthropic_client — Anthropic Messages（WireApi::AnthropicMessages）：Claude
//!
//! 共享类型（Message/ContentBlock/GenerationEvent/Provider trait）在 types；
//! factory — 构造入口（按 wire 把已合流的构造参数变成 Provider 实例）；
//! registry — 模型路由（模型名 → Provider 配置模板 + ctx 声明）；
//! retry — 指数退避重试（Provider 调用的建立阶段与 loop 的流内重试共用同一退避口径）。
//!
//! 模块只收「已解析的输入」（ProviderConfig / ProviderInfo），不认识产品配置
//! （wem.json、AgentSettings）；从配置到输入的过程在产品侧装配（agent::endpoints）。

pub mod anthropic_client;
pub mod chat_client;
pub mod discovery;
pub mod factory;
pub mod http;
pub mod registry;
pub mod responses_client;
pub mod retry;
#[cfg(test)]
pub mod test_support;
pub mod types;

pub use factory::build_provider;
pub use registry::ModelRegistry;
// normalize_model 定义在 wem-protocol::provider（模型名规范跟着模型条目定义走），
// re-export 保持各 wire 实现的 super::normalize_model 引用不变
pub use types::*;
pub use wem_protocol::agent::provider::normalize_model;
