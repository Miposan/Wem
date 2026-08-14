//! 权限协议 — 客户端展示权限决策、传审批决定所需的数据模型

use serde::{Deserialize, Serialize};

/// 权限模式 — 对话级状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    #[default]
    Bypass,
}

/// 规则行为 — allow / deny / ask
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Behavior {
    Allow,
    Deny,
    Ask,
}

/// 规则值 — `ToolName` 或 `ToolName(content)`
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RuleValue {
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_content: Option<String>,
}

impl RuleValue {
    pub fn tool(name: impl Into<String>) -> Self {
        Self { tool_name: name.into(), rule_content: None }
    }

    pub fn with_content(name: impl Into<String>, content: impl Into<String>) -> Self {
        Self { tool_name: name.into(), rule_content: Some(content.into()) }
    }
}

/// 规则来源 — 决定优先级与落盘位置。优先级：Session > Project > Global。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSource {
    Global,
    Project,
    Session,
}

impl RuleSource {
    pub fn priority(self) -> u8 {
        match self {
            Self::Global => 0,
            Self::Project => 1,
            Self::Session => 2,
        }
    }
}

/// 一条完整规则
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRule {
    pub source: RuleSource,
    pub behavior: Behavior,
    pub value: RuleValue,
}

/// 决策原因 — 供 UI 呈现"为什么问/为什么允许"，也用于 bypass-immune 判定
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionReason {
    Rule { rule: PermissionRule },
    Mode { mode: PermissionMode },
    WorkingDir { reason: String },
    SafetyCheck { reason: String },
    Default,
}

/// 决策输出 — 引擎 check() 的返回值
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
pub enum Decision {
    Allow { reason: DecisionReason },
    Ask {
        message: String,
        reason: DecisionReason,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        suggestions: Vec<RuleUpdate>,
    },
    Deny { message: String, reason: DecisionReason },
}

impl Decision {
    pub fn behavior(&self) -> Behavior {
        match self {
            Self::Allow { .. } => Behavior::Allow,
            Self::Ask { .. } => Behavior::Ask,
            Self::Deny { .. } => Behavior::Deny,
        }
    }

    pub fn is_allow(&self) -> bool {
        matches!(self, Self::Allow { .. })
    }

    pub fn default_ask(tool_name: &str) -> Self {
        Self::Ask {
            message: format!("Wem 请求使用 {}，尚未授权", tool_name),
            reason: DecisionReason::Default,
            suggestions: Vec::new(),
        }
    }
}

/// 用户在弹窗选"始终允许/始终拒绝"时产生
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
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
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowAlways { rule: RuleValue },
    Deny,
    DenyAlways { rule: RuleValue },
}
