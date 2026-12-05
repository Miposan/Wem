//! ModelContext 中的有序条目。
//!
//! 环境条目和对话消息共用一份列表，由 ContextType 区分。system 与工具声明是
//! ModelContext 的字段（恒在、结构上必然唯一），不在条目里——它们的位置不是
//! 这一列顺序的事。

use crate::agent::ledger::LedgerMessage;

/// ModelContext 条目的顶层分类（环境类与对话消息共用一份列表时靠它区分）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContextType {
    Environment,
    Message,
}

/// 一次组装产物里的一项。消息是账本消息：出线的那份由 daemon 投影。
#[derive(Clone)]
pub enum ContextEntry {
    Runtime { initial: bool, content: String },
    Hook(LedgerMessage),
    Message(LedgerMessage),
}

impl ContextEntry {
    pub fn context_type(&self) -> ContextType {
        match self {
            Self::Message(_) => ContextType::Message,
            Self::Runtime { .. } | Self::Hook(_) => ContextType::Environment,
        }
    }
}
