//! Provider 构造 —— 已合流的端点参数 → Provider 实例
//!
//! 模块只收「已经合流好的构造参数」（ProviderConfig），按 wire 分发到具体实现。
//! 从产品配置到这些参数的读取与合流不在这层——那是产品侧装配的事
//! （core 的 agent::endpoints），provider 模块不认识配置格式与全局设置。
//! 模型名怎么找到这份配置、声明了多大上下文窗口，是 registry 的事。

use std::sync::Arc;

use wem_protocol::agent::provider::WireApi;

use crate::{Provider, ProviderConfig};
use crate::{anthropic_client, chat_client, responses_client};

/// 从一份端点配置造出一个模型实现。装配时交进来（registry 默认用
/// provider_builder，测试可以换成按脚本吐事件的假实现）。
pub type ProviderBuilder = Arc<dyn Fn(&ProviderConfig) -> Arc<dyn Provider> + Send + Sync>;

/// 按 wire 协议构造 Provider 实例（模块唯一的构造入口）
pub fn build_provider(cfg: ProviderConfig) -> Arc<dyn Provider> {
    match cfg.wire {
        WireApi::Chat => Arc::new(chat_client::ChatClient::new(cfg)),
        WireApi::Responses => Arc::new(responses_client::ResponsesClient::new(cfg)),
        WireApi::AnthropicMessages => Arc::new(anthropic_client::AnthropicClient::new(cfg)),
    }
}

/// 生产用的造法：按端点配置里的协议现造。路由表未注入造法时用它。
pub fn provider_builder() -> ProviderBuilder {
    Arc::new(|config| build_provider(config.clone()))
}
