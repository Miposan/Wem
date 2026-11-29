//! ContextView — 一次上下文预览的内核读模型
//!
//! 「下一步会发什么给模型」的只读视图：条目、占用与统计。出线的 ContextSnapshot
//! 由 daemon 投影，那边只把条目里的账本消息换成接口消息，其余原样带走。
//! 条目形状与登记口径都在这里定一次，界面看到的构成与本内核看到的是同一份。

use wem_protocol::wire::agent::context::{CompactStatus, ContextTokenUsage, ContextUsageSample};

use super::entry::ContextEntry;
use crate::agent::ledger::MessageKind;

pub struct ContextView {
    /// 本次预览按哪个模型算的（预算与窗口都随它）
    pub model: String,
    /// 组装顺序的条目；消息是账本消息
    pub entries: Vec<ContextEntry>,
    pub stats: ContextStats,
    pub tokens: ContextTokenUsage,
    pub compact: CompactStatus,
    pub last_usage: ContextUsageSample,
    pub recent_usage: Vec<ContextUsageSample>,
}

/// 上下文条目的统计（内核侧）：环境项与消息各计多少，消息再按种类与来源分两轴
pub struct ContextStats {
    pub environment_count: usize,
    pub message_count: usize,
    pub by_kind: Vec<(MessageKind, usize)>,
    pub by_sender: Vec<(String, usize)>,
}
