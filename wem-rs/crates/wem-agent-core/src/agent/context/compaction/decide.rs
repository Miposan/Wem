//! 压缩决策 — 「这次要不要压、怎么压」的唯一判据
//!
//! 输入全是已经量好的量：占用只有一个出口（ContextUsage::used），视图只有
//! 一份（MessageView）。阈值（压缩线、热区、窗口一半）与全部判据都收在这里，
//! 组装管线只按返回值执行——判断散在管线里，同一段代码就会对同一个量给出
//! 两个答案（一边读估算、一边读校准后的占用），压完的结论也就各说各话。

use crate::agent::context::ContextPolicy;
use crate::agent::ledger::LedgerMessage;

use super::masking::{self, FoldPlan};
use super::unit::{self, compact_line_tokens, hot_window_tokens, summary_target_tokens};

/// 同一步里已经走到哪一步
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Progress {
    /// 这一步已经机械折叠过一次。它同时是两件事的依据：再折一次只会把刚写好的
    /// 摘要又折一遍（终止保证），以及压完要看是否落到窗口一半以下（50% 判据）
    pub(crate) folded: bool,
    /// 上一圈的占用：同步摘要用，不降就停（再压一次只多付一次模型调用）
    pub(crate) previous_used: Option<u32>,
}

/// 后台摘要此刻能不能起（在途 / 待应用 / 压不动达上限）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SummaryGate {
    Allowed,
    Busy,
    Exhausted,
}

/// 决策的完整输入
pub(crate) struct View<'a> {
    /// 本步占用：唯一出口（调用方先从 ContextUsage 读回，再交进来）
    pub(crate) used: u32,
    pub(crate) budget: u32,
    pub(crate) policy: &'a ContextPolicy,
    /// 内存视图：压缩范围与机械折叠的成品都从这里算
    pub(crate) messages: &'a [LedgerMessage],
    pub(crate) progress: Progress,
    pub(crate) summary_gate: SummaryGate,
    /// 有没有 provider：没有就只能挂后台，不能同步等
    pub(crate) provider: bool,
    /// 机械折叠的摘要措辞
    pub(crate) prompt: &'a dyn crate::agent::prompt_text::PromptText,
}

/// 这一步怎么压
pub(crate) enum CompactStep {
    Stop(StopReason),
    /// 折这一份，落账后继续下一圈
    Mechanical(FoldPlan),
    /// 把同一段交给摘要
    Summary {
        keep_tail_messages: usize,
        mode: SummaryMode,
    },
}

/// 停手的原因（不压缩也留痕：上游只看得到「占用停在七成」）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopReason {
    BelowLine,
    NoRange,
    Busy,
    Exhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SummaryMode {
    /// 装得下窗口：挂后台，本步照发，结果下一个 step 边界接上
    Background,
    /// 装不下窗口：本步同步等一次
    Blocking,
}

impl StopReason {
    pub(crate) fn trace(&self, used: u32, budget: u32) {
        match self {
            Self::BelowLine => {}
            Self::NoRange => tracing::warn!(used, budget, "触线但热区外没有内容，本次不压缩"),
            Self::Busy => tracing::debug!(used, budget, "摘要任务在途或待应用，本次不再起"),
            Self::Exhausted => tracing::warn!(used, budget, "压不动已达上限，本次不压缩"),
        }
    }
}

/// 「要不要压」的唯一判据
pub(crate) fn decide(view: View<'_>) -> CompactStep {
    let line = compact_line_tokens(view.budget, view.policy.compact_threshold);
    let hot = hot_window_tokens(view.budget, view.policy.compact_threshold);
    // 收工：低于压缩线。刚折过一次的话还得看它压到哪——机械折叠只丢过程、
    // 正文一条不删，压到刚过线而正文仍占着大半个窗口，这次压缩没换来余地
    if view.used <= line
        && !(view.progress.folded && view.used > summary_target_tokens(view.budget))
    {
        return CompactStep::Stop(StopReason::BelowLine);
    }
    // 范围 = 热区之前。边界只有一处定义，且与「机械压不压得动」无关——
    // 两种手段压的是同一段，机械算不出范围不该把摘要也一起卡死
    let Some(cutoff) = unit::hot_boundary(view.messages, hot) else {
        return CompactStep::Stop(StopReason::NoRange);
    };
    let keep_tail_messages = view.messages.len() - cutoff;
    // 手段一：机械折叠。够不够小的判据是「压完离压缩线还得差一个热区的余量」，
    // 下一步再长一屏也不会立刻又触线。按比例判（≤ 原来的 3/4）压完可能仍贴着
    // 线，于是每一步都压一次、缓存每步失效
    if !view.progress.folded
        && let Some(plan) = masking::plan(view.messages, cutoff, view.prompt)
        && plan.after_tokens + hot <= line
    {
        return CompactStep::Mechanical(plan);
    }
    // 手段二：同一段交给摘要
    match view.summary_gate {
        SummaryGate::Allowed => {}
        SummaryGate::Busy => return CompactStep::Stop(StopReason::Busy),
        SummaryGate::Exhausted => return CompactStep::Stop(StopReason::Exhausted),
    }
    let shrinks = view
        .progress
        .previous_used
        .is_none_or(|previous| view.used < previous);
    let mode = if view.used > view.budget && view.provider && shrinks {
        SummaryMode::Blocking
    } else {
        SummaryMode::Background
    };
    CompactStep::Summary {
        keep_tail_messages,
        mode,
    }
}

/// 压完之后是否仍贴着压缩线（压不动的判据，与 decide 的收工判据同源）
pub(crate) fn over_line(used: u32, budget: u32, policy: &ContextPolicy) -> bool {
    used >= compact_line_tokens(budget, policy.compact_threshold)
}
