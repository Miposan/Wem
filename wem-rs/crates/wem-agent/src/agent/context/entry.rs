//! ModelContext 中的有序条目。
//!
//! 环境条目和对话消息共用一份列表，由 ContextType 区分。这样既保留真实
//! 输入顺序，也避免把 System、工具声明和运行时信息塞进历史消息。

use crate::agent::ledger::LedgerMessage;
use crate::agent::tools::AgentToolSet;

/// ModelContext 条目的顶层分类（环境类与对话消息共用一份列表时靠它区分）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ContextType {
    Environment,
    Message,
}

/// 一次组装产物里的一项。消息是账本消息：出线的那份由 daemon 投影。
#[derive(Clone)]
pub enum ContextEntry {
    System(String),
    ToolSet(AgentToolSet),
    Runtime { initial: bool, content: String },
    Hook(LedgerMessage),
    Message(LedgerMessage),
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
