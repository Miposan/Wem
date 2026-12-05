//! GenerationEvent — Provider 统一输出的模型生成事件

use std::pin::Pin;

use futures::Stream;
use serde::{Deserialize, Serialize};

use crate::provider::error::ProviderError;
use crate::vocabulary::usage::Usage;

/// 事件可能来自流式响应，也可能由一次性响应拆分而来。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GenerationEvent {
    TextDelta {
        text: String,
    },
    ToolCallBegin {
        id: String,
        name: String,
    },
    ToolCallDelta {
        id: String,
        args_json: String,
    },
    ToolCallEnd {
        id: String,
    },
    ThinkingDelta {
        text: String,
    },
    /// 思考块的签名（Anthropic 系：签名在生成过程中单独送一次；捕获后随
    /// Thinking 块落盘，回传时原样带回）
    ThinkingSignature {
        signature: String,
    },
    Done {
        usage: Usage,
    },
}

pub type GenerationEventStream =
    Pin<Box<dyn Stream<Item = Result<GenerationEvent, ProviderError>> + Send>>;
