//! wem-provider — 和模型提供方打交道的那一层
//!
//! 三种 wire 实现（协议差异全部收敛在这里）：
//! - chat_client — OpenAI Chat Completions（WireApi::Chat）：glm/kimi/qwen
//! - responses_client — OpenAI Responses（WireApi::Responses）：deepseek（默认）
//! - anthropic_client — Anthropic Messages（WireApi::AnthropicMessages）：Claude
//!
//! 其余文件各管一件事：
//! - endpoint — 端点声明（provider 的输入词汇：协议族、模型条目、端点本身）
//! - content — 内部的内容块与工具结果引用（内核记历史、三种 wire 投影都用它）
//! - role — 发给模型时这条内容算谁的
//! - types — 共享类型（流式事件、Provider trait、错误、构造参数）
//! - generation_stream — 一次生成的流句柄：事件原样透传，边过边攒成完整回复
//!   （AssistantReply / ToolCall 也住这里）
//! - message — 发给模型的一条消息（会话消息投影后的形状）
//! - usage — 服务商回报的用量（Usage）：各协议的原始分量归一到这里
//! - factory — 构造契约（ProviderFactory）与生产造法：按 wire 把端点配置变成 Provider 实例
//! - registry — 声明与路由：模型名 → 走哪条 wire、上下文预算
//! - discovery — 调端点的模型列表接口
//! - http — 共享 HTTP 客户端、header 应用、状态码到错误的映射、SSE 拆包
//! - retry — 指数退避重试（Provider 调用的建立阶段与 loop 的流内重试共用同一退避口径）
//!
//! 模块只收「已解析的输入」（ProviderConfig / ProviderInfo），不认识产品配置
//! （wem.json、AgentSettings）；从配置到输入的过程在产品侧装配（agent::endpoints）。

#![warn(unreachable_pub)]

pub mod anthropic_client;
pub mod chat_client;
pub mod content;
pub mod discovery;
pub mod endpoint;
pub mod factory;
pub mod generation_stream;
pub mod http;
pub mod message;
pub mod registry;
pub mod responses_client;
pub mod retry;
pub mod role;
#[cfg(test)]
mod tests;
pub mod types;
mod usage;

pub use content::{ContentBlock, ToolArtifactRef};
pub use endpoint::{ModelInfo, ProviderInfo, WireApi, normalize_model};
pub use factory::{ProviderFactory, WireFactory, build_provider};
pub use generation_stream::{AssistantReply, GenerationStream, ToolCall};
pub use message::ProviderMessage;
pub use registry::ModelRegistry;
pub use role::Role;
pub use types::*;
pub use usage::{Usage, from_anthropic_parts, has_any};
