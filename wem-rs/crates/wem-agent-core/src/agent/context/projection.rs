//! Provider 投影 — 内部 LedgerMessage 摊成发给模型的形状。
//!
//! 真实请求与摘要请求共用这一份：摘要请求要命中 prompt cache，前缀必须与
//! 真实请求逐字节一致，投影规则各写一份就开始漂移。

use crate::agent::ledger::MessageKind;
use crate::vocabulary::{ContentBlock, Role};

use crate::agent::ledger::LedgerMessage;
use crate::vocabulary::ProviderMessage;

/// ToolResult 里的 artifact 引用补进正文头部：模型看到的是「输出被截断、
/// 全文在哪个文件」，而不是一份没头没尾的结果。
pub(crate) fn project(message: &LedgerMessage) -> ProviderMessage {
    let role = match message.kind() {
        MessageKind::Assistant => Role::Assistant,
        _ => Role::User,
    };
    let mut content = message.content().to_vec();
    for block in &mut content {
        if let ContentBlock::ToolResult {
            content: result,
            artifact: Some(artifact),
            ..
        } = block
        {
            result.insert(
                0,
                ContentBlock::Text {
                    text: artifact.model_reference(),
                },
            );
        }
    }
    ProviderMessage { role, content }
}
