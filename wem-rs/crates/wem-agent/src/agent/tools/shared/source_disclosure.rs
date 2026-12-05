//! 来源控制面：给 Agent 查询工具来源的状态与 operation 目录。
//!
//! 来源是工具的归组单位；模型仍调用具体 operation。这里的两个
//! operation 只读注册表派生出的 SourceView，不改变授权，也不等同于本次
//! 模型请求已经声明了列出的工具。

use crate::agent::tools::ToolContext;

/// 来源相对当前工具集的披露状态。
///
/// 四个状态都在回答同一个问题：为什么这个来源的 operation 不在本轮请求里，
/// 要让它出现得做什么。状态与随之要说的话长在同一个类型上——按标签字符串
/// 相等去分支，改一次文案提示就静默消失了
#[derive(Debug, Clone, Copy)]
pub(crate) enum DisclosureStatus {
    /// 核心来源：始终在工具集里
    Direct,
    /// 已启用，但 tool schema 预算满了，本轮被推迟
    Deferred,
    /// 已启用且本轮已声明
    Enabled,
    /// 未在本轮工具集中声明（用户没 opt-in）
    OptIn,
}

impl DisclosureStatus {
    /// 抬头里的短标签
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Deferred => "deferred",
            Self::Enabled => "enabled",
            Self::OptIn => "opt-in",
        }
    }

    /// 这个状态下模型该做什么；None = 无需交代（已经能调，或本来就常在）
    pub(crate) fn hint(self) -> Option<&'static str> {
        match self {
            Self::OptIn => Some(
                "This source is not declared in the current tool set. Call source_set_enabled \
                 with this source id to expose its operations in the next step.",
            ),
            Self::Deferred => Some(
                "This source is enabled but the tool schema budget is full, so its \
                 operations were left out of the current declarations. Disable another \
                 optional source with source_set_enabled to free budget; this source's \
                 operations appear in the next step.",
            ),
            Self::Direct | Self::Enabled => None,
        }
    }
}

pub(crate) fn disclosure_status(ctx: &ToolContext, source_id: &str) -> DisclosureStatus {
    if crate::agent::tools::is_core_source(source_id) {
        DisclosureStatus::Direct
    } else if ctx.resources.deferred_sources.contains(source_id) {
        DisclosureStatus::Deferred
    } else if ctx.resources.active_sources.contains(source_id) {
        DisclosureStatus::Enabled
    } else {
        DisclosureStatus::OptIn
    }
}

pub(crate) fn runtime_detail(source_id: &str) -> Option<String> {
    (source_id == "builtin:shell")
        .then(|| crate::agent::process::commands::current().runtime_detail())
}
