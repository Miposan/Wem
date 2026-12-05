//! Provider — 只和外面说话的那一层：传输、容错、流句柄、三条 wire
//!
//! 三层分工：
//! - vocabulary（引擎共用的词汇：内容块、角色、消息、用量）
//! - model（端点声明、路由与窗口、按 wire 造、发现）
//! - provider（本目录：http、retry、stream、api/）
//!
//! 判据：加一种块只动 vocabulary；加一条 wire 只加 api/ 一个文件；
//! 改窗口预算只动 model。词汇与路由都不埋进 wire 层——context/ 要读窗口，
//! 它不该因此依赖整个 provider。
//!
//! 协议差异只收在 api/ 里：
//! - api::chat — OpenAI Chat Completions（WireApi::Chat）：glm/kimi/qwen
//! - api::responses — OpenAI Responses（WireApi::Responses）：deepseek（默认）
//! - api::anthropic — Anthropic Messages（WireApi::AnthropicMessages）：Claude
//!
//! - http — 共享 HTTP 客户端、header 应用、状态码到错误的映射、SSE 拆包
//! - retry — 指数退避重试（建立阶段与 loop 的流内重试共用同一退避口径）
//! - stream — 一次生成的流句柄：事件原样透传，边过边攒成完整回复
//! - provider / event / error / config / tool_def — 对外说的话，一个概念一个文件：
//!   Provider trait、生成事件、错误与三家共用的构造入口、构造参数、工具声明
//!
//! 本模块只收「已解析的输入」（ProviderConfig / ProviderInfo），不认识产品配置
//! （wem.json、AgentSettings）；从配置到输入的过程在产品侧装配（agent::endpoints）。

pub mod api;
pub mod config;
pub mod error;
pub mod event;
pub mod http;
mod provider;
pub mod retry;
pub mod stream;
pub mod tool_def;

pub use config::ProviderConfig;
pub use error::{
    ProviderError, api_error, api_error_with_retry_after, network_error, rate_limit_error,
    response_retry_after,
};
pub use event::{GenerationEvent, GenerationEventStream};
pub use provider::Provider;
pub use stream::{AssistantReply, GenerationStream, ToolCall};
pub use tool_def::ToolDef;
