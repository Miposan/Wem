//! Provider trait — 三条 wire 共同对外的那件事：给一段输入，产出一次生成

use async_trait::async_trait;

use crate::provider::error::ProviderError;
use crate::provider::stream::GenerationStream;
use crate::provider::tool_def::ToolDef;
use crate::vocabulary::message::ProviderMessage;

/// 模型与生成参数已经包含在构造时的 ProviderConfig 中。一个实例对应一份
/// Turn 配置快照，Step 之间不会重新读取会话设置。
#[async_trait]
pub trait Provider: Send + Sync {
    async fn stream_generation(
        &self,
        system: &str,
        messages: &[ProviderMessage],
        tools: &[ToolDef],
    ) -> Result<GenerationStream, ProviderError>;

    /// 一次性生成：等完整文本再返回。
    ///
    /// 与流式接口同形（system + messages + tools）：摘要这类调用要复用前缀
    /// 缓存，工具定义必须一致——缓存按 tools → system → messages 比对，
    /// 少带一段，后面整段历史都按全价重算
    async fn complete_generation(
        &self,
        system: &str,
        messages: &[ProviderMessage],
        tools: &[ToolDef],
    ) -> Result<String, ProviderError>;
}
