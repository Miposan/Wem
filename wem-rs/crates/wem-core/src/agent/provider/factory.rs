//! Provider 构造入口 —— 已合流的端点参数 → Provider 实例
//!
//! 模块只收「已经合流好的构造参数」（ProviderConfig），按 wire 分发到具体实现。
//! 从产品配置到这些参数的读取与合流不在这层——那是产品侧装配的事
//! （core 的 agent::endpoints），provider 模块不认识配置格式与全局设置。

use std::sync::Arc;

use wem_protocol::provider::WireApi;

use super::types::{Provider, ProviderConfig};
use super::{anthropic_client, chat_client, responses_client};

/// 按 wire 协议构造 Provider 实例（模块唯一的构造入口）
pub fn build_provider(wire: WireApi, cfg: ProviderConfig) -> Arc<dyn Provider> {
    match wire {
        WireApi::Chat => Arc::new(chat_client::ChatClient::new(cfg)),
        WireApi::Responses => Arc::new(responses_client::ResponsesClient::new(cfg)),
        WireApi::AnthropicMessages => Arc::new(anthropic_client::AnthropicClient::new(cfg)),
    }
}
