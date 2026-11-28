//! ModelContext 中的有序条目。
//!
//! 环境条目和对话消息共用一份列表，由 ContextType 区分。这样既保留真实
//! 输入顺序，也避免把 System、工具声明和运行时信息塞进历史消息。

use wem_protocol::wire::agent::message::Message;

use crate::agent::tools::AgentToolSet;

/// ModelContext 条目的顶层分类（环境类与对话消息共用一份列表时靠它区分）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ContextType {
    Environment,
    Message,
}

#[derive(Clone)]
pub(crate) enum ContextEntry {
    System(String),
    ToolSet(AgentToolSet),
    Runtime { initial: bool, content: String },
    Hook(Message),
    Message(Message),
}

impl ContextEntry {
    pub(crate) fn context_type(&self) -> ContextType {
        match self {
            Self::Message(_) => ContextType::Message,
            Self::System(_) | Self::ToolSet(_) | Self::Runtime { .. } | Self::Hook(_) => {
                ContextType::Environment
            }
        }
    }
}
