//! ContextView — 一次上下文预览的内核读模型
//!
//! 「下一步会发什么给模型」的只读视图：条目、占用与统计。出线的 ContextSnapshot
//! 由 daemon 投影：条目里的账本消息换成接口消息，占用按线上字段名重排。
//! 条目形状与登记口径都在这里定一次，界面看到的构成与本内核看到的是同一份。

use super::manager::ModelContext;
use super::metering::usage::UsageSamples;
use crate::agent::ledger::MessageKind;

pub struct ContextView {
    /// 本次预览按哪个模型算的（预算与窗口都随它）
    pub model: String,
    /// 组装产物本身：system 与工具声明是字段，条目是环境项与消息
    pub context: ModelContext,
    pub stats: ContextStats,
    /// 这一次的占用与分账（与 Usage 事件同一个出口）
    pub usage: UsageSamples,
}

/// 上下文条目的统计（内核侧）：环境项与消息各计多少，消息再按种类与来源分两轴
pub struct ContextStats {
    pub environment_count: usize,
    pub message_count: usize,
    pub by_kind: Vec<(MessageKind, usize)>,
    pub by_sender: Vec<(String, usize)>,
}
