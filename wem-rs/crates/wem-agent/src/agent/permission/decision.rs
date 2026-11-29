//! 判决与回执 — 为什么这么判，以及用户怎么答。
//!
//! 三种词各说一件事：DecisionReason（这次为什么问 / 为什么放行）、RuleUpdate
//! （用户选「始终允许/始终拒绝」时产生的一条规则变更）、ApprovalDecision（弹窗
//! 四态的选择）。都出线：出线的那一份在 wem-protocol 的 wire/agent/permission，
//! 由 daemon 投影。

use serde::{Deserialize, Serialize};

use super::rule::{Behavior, PermissionRule, RuleSource, RuleValue};

// ─── 放行凭据 ─────────────────────────────────────────────────

/// 通过权限门的凭据。
///
/// 它是工具执行上下文（ToolContext）的构造前提：拿不到凭据就构造不出上下文，
/// 也就跑不了任何工具。构造函数只在权限域（permission 及其子模块）里可见，
/// 也就是说凭据只能由权限引擎签发——判定放行（PermissionEngine::check）或
/// 用户点头（PermissionEngine::apply_approval）两处。
///
/// 这条路让「执行必须先过权限门」成为类型事实，而不是执行链上某个调用点的
/// 自觉。行为面由 runtime 的 tool_gate 测试钉住。
#[derive(Debug, Clone)]
pub struct Clearance(());

impl Clearance {
    /// 签发。可见性是这条不变量的执法者：权限域之外没有第二处能造出来
    pub(in crate::agent::permission) fn grant() -> Self {
        Self(())
    }

    /// 测试用凭据：用例直接驱动工具本体时用（生产代码里没有这条通道）
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self(())
    }
}

/// 决策原因 — 供界面呈现「为什么问 / 为什么允许」，也用于审计与排查
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DecisionReason {
    Rule {
        rule: PermissionRule,
    },
    SafetyCheck {
        reason: String,
    },
    /// 免打扰（bypass）开关放行——与「无规则命中」可区分，日志/界面
    /// 才能回答「为什么没问我权限」
    Bypass,
    /// 无规则命中时的链尾放行（缺省放行模型——规则表达一切，无模式开关）
    Default,
}

/// 用户在弹窗选「始终允许/始终拒绝」时产生
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RuleUpdate {
    AddRules {
        destination: RuleSource,
        rules: Vec<RuleValue>,
        behavior: Behavior,
    },
    RemoveRules {
        destination: RuleSource,
        rules: Vec<RuleValue>,
        behavior: Behavior,
    },
}

/// 用户在权限弹窗的选择（四态）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ApprovalDecision {
    AllowOnce,
    AllowAlways { rule: RuleValue },
    Deny,
    DenyAlways { rule: RuleValue },
}
