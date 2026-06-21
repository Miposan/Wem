//! 权限系统数据模型
//!
//! 照搬 Claude Code `src/types/permissions.ts`，适配 Rust + local-first 单用户。
//! 仅保留 Wem 架构有对应物的部分（砍企业策略 / 分类器 / 沙箱 / swarm）。

use serde::{Deserialize, Serialize};

// ─── 权限模式 ──────────────────────────────────────────────────

/// 权限模式 — 对话级状态，决定"多激进地自动批准"。
///
/// 对标 Claude Code 的 default / acceptEdits / bypassPermissions。
/// 砍掉 plan（P1 再加，枚举预留语义）/ dontAsk / auto / bubble（企业/分类器/内部）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// 每个写操作 / Bash 都问（fail-closed 默认）
    #[default]
    Default,
    /// 工作区内文件编辑自动批准；Bash / MCP / 区外写仍问
    AcceptEdits,
    /// 跳过所有 prompt，但 deny / ask / safetyCheck 三道防线仍生效
    Bypass,
    /// 只读规划模式：读自动批准，写拒绝（规划阶段不改文件，对标 Claude Code plan mode）
    Plan,
}

// ─── 行为三态 ──────────────────────────────────────────────────

/// 规则行为 — 一条规则是 allow / deny / ask 哪一种
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Behavior {
    Allow,
    Deny,
    Ask,
}

// ─── 规则 ──────────────────────────────────────────────────────

/// 规则值 — `ToolName` 或 `ToolName(content)`
///
/// `rule_content` 为 None 表示 tool-wide（整个工具）。
/// 对照 Claude Code `PermissionRuleValue`。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RuleValue {
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_content: Option<String>,
}

impl RuleValue {
    /// 构造 tool-wide 规则值
    pub fn tool(name: impl Into<String>) -> Self {
        Self { tool_name: name.into(), rule_content: None }
    }

    /// 构造 content-specific 规则值
    pub fn with_content(name: impl Into<String>, content: impl Into<String>) -> Self {
        Self { tool_name: name.into(), rule_content: Some(content.into()) }
    }
}

/// 规则来源 — 决定优先级与落盘位置
///
/// 对标 Claude Code 的 8 源，Wem 单用户精简为 3 源：
/// 砍掉 userSettings/flagSettings/policySettings/cliArg/command（企业/命令行/远程策略层）。
/// 优先级：Session > Project > Global。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSource {
    /// `~/.wem/permissions.json`（全局用户配置）
    Global,
    /// `.wem/permissions.json`（项目级配置）
    Project,
    /// 会话内临时（内存，不落盘；含"本次会话始终允许"）
    Session,
}

impl RuleSource {
    /// 优先级数值，越大越优先。同内容规则，高优先级覆盖低优先级。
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

// ─── 决策原因 ──────────────────────────────────────────────────

/// 决策原因 — 供 UI 呈现"为什么问/为什么允许"，也用于 bypass-immune 判定。
///
/// 对照 Claude Code `PermissionDecisionReason`（11 种），Wem 保留 5 种核心：
/// 砍掉 subcommandResults / permissionPromptTool / hook / asyncAgent / sandboxOverride /
/// classifier（Bash 拆分 / 远程 prompt 工具 / hooks / 异步 agent / 沙箱 / ML 分类器）。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionReason {
    /// 命中规则
    Rule { rule: PermissionRule },
    /// 模式决定（bypass / acceptEdits）
    Mode { mode: PermissionMode },
    /// 工作目录边界
    WorkingDir { reason: String },
    /// 危险路径检查（bypass-immune）
    SafetyCheck { reason: String },
    /// fail-closed 兜底（无规则匹配的默认 Ask）
    Default,
}

// ─── 决策输出 ──────────────────────────────────────────────────

/// 决策输出 — 引擎 check() 的返回值
///
/// 对照 Claude Code `PermissionDecision`（Allow/Ask/Deny）。
/// 用 `#[serde(tag = "behavior")]` 序列化为 `{behavior, ...}`，与 AgentEvent 风格一致。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
pub enum Decision {
    Allow {
        reason: DecisionReason,
    },
    Ask {
        message: String,
        reason: DecisionReason,
        /// 建议的快捷选项（UI 据此提供"始终允许 Read(src/**)"等）
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        suggestions: Vec<RuleUpdate>,
    },
    Deny {
        message: String,
        reason: DecisionReason,
    },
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

    /// 构造 fail-closed 默认 Ask（无规则匹配时）
    pub fn default_ask(tool_name: &str) -> Self {
        Self::Ask {
            message: format!("Wem 请求使用 {}，尚未授权", tool_name),
            reason: DecisionReason::Default,
            suggestions: Vec::new(),
        }
    }
}

// ─── 规则更新 ──────────────────────────────────────────────────

/// 用户在弹窗选"始终允许/始终拒绝"或"切换模式"时产生
///
/// 对照 Claude Code `PermissionUpdate`（6 种），Wem 保留 3 种：
/// 砍掉 replaceRules / addDirectories / removeDirectories（目录追加走规则，replace 暂不需要）。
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
    SetMode {
        destination: RuleSource,
        mode: PermissionMode,
    },
}

// ─── 用户审批决定 ──────────────────────────────────────────────

/// 用户在权限弹窗的选择。对照原 `resolve_permission(approved: bool)` 升级为四态。
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// 本次允许（不落盘，仅执行这一次）
    AllowOnce,
    /// 始终允许（落 Session 规则 + 缓存）
    AllowAlways { rule: RuleValue },
    /// 本次拒绝
    Deny,
    /// 始终拒绝（落 Session deny 规则）
    DenyAlways { rule: RuleValue },
}
