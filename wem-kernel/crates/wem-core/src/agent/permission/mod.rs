//! Permission Engine — 工具执行前的权限拦截与决策
//!
//! 照搬 Claude Code `permissions.ts`（顶层调度 `hasPermissionsToUseToolInner`）+
//! `filesystem.ts`（read/write 决策层），适配 Rust + local-first 单用户。
//!
//! # 核心认知：bypass 不是万能钥匙
//!
//! `Bypass` 模式只跳过 mode 判断（step 2a）和 allow 规则（step 3）。
//! 以下三道防线对 Bypass **免疫**（即使 Bypass 也返回 Ask/Deny）：
//! - **1d** deny 规则 → Deny
//! - **1f** content-specific ask 规则 → Ask
//! - **1g** 危险路径 safetyCheck（.git/.wem/wem.toml/shell config/Windows 可疑模式）→ Ask
//!
//! # 决策流（check）
//!
//! ```text
//! 0.  工具自身检查（Bash 命令分类等）       → 工具返回 deny/ask 则尊重
//! 1d. deny 规则                              → Deny   ┐
//! 1f. ask 规则                               → Ask    ├ bypass-immune
//! 1g. 危险路径 safetyCheck                   → Ask    ┘
//! ─────────────────────────────────────────────────
//! 2a. mode = Bypass                          → Allow  ← bypass 在此生效
//! 2b. mode = AcceptEdits + 工作区内写        → Allow
//! 3.  allow 规则                             → Allow
//! 4.  默认                                    → Ask（fail-closed）
//! ```
//!
//! # 模块组织
//!
//! - `model` — 数据模型（Mode/Behavior/Rule/Decision/Reason/Update/Approval）
//! - `safety` — 危险路径保护（bypass-immune 检查）
//! - `rule` — 规则解析与匹配（globset 路径匹配 + 命令前缀匹配）
//! - `config` — `.wem/permissions.json` 加载

pub mod config;
pub mod model;
pub mod rule;
pub mod safety;

pub use config::{global_config_path, home_dir, project_config_path, LoadedRule, PermissionConfig};
pub use model::*;
pub use rule::{command_matches, parse_rule, path_matches, rule_to_string};
pub use safety::{check_path_safety, contains_path_traversal, path_in_working_dirs};

use std::path::{Path, PathBuf};

// ─── 依赖方向说明 ──────────────────────────────────────────────
// 本模块不依赖 `tools::Tool`（避免循环依赖）。loop_runner 从 Tool 提取信息
// 构造 `ToolCall` 后传入 `check`。`tools` 反向依赖本模块的 `Decision`。

/// 一次工具调用的权限相关信息（由 loop_runner 从 Tool 提取）
pub struct ToolCall<'a> {
    pub name: &'a str,
    /// 目标路径（file_read/write/edit 提供）
    pub path: Option<PathBuf>,
    /// 目标命令（shell_exec 提供）
    pub command: Option<String>,
    /// 是否只读（false = 写操作，决定 acceptEdits 是否自动批准）
    pub is_read_only: bool,
    /// 工具自身的内容级检查（Bash 命令分类等），None = passthrough
    pub tool_decision: Option<Decision>,
}

// ─── RuleSet ───────────────────────────────────────────────────

/// 规则匹配器（持有本次调用的 path/command，供 RuleSet 匹配判断）
struct RuleMatcher<'a> {
    tool_name: &'a str,
    path: Option<&'a Path>,
    command: Option<&'a str>,
}

impl<'a> RuleMatcher<'a> {
    /// 判断一条规则是否匹配本次调用
    fn matches(&self, rule: &PermissionRule) -> bool {
        if rule.value.tool_name != self.tool_name {
            return false;
        }
        match &rule.value.rule_content {
            None => true, // tool-wide 匹配所有
            Some(content) => {
                if let Some(path) = self.path {
                    path_matches(content, path)
                } else if let Some(cmd) = self.command {
                    command_matches(content, cmd)
                } else {
                    false
                }
            }
        }
    }
}

/// 规则集 — 分 behavior 存储，组内按 source 优先级降序（Session 在前）
#[derive(Default)]
pub struct RuleSet {
    allow: Vec<PermissionRule>,
    deny: Vec<PermissionRule>,
    ask: Vec<PermissionRule>,
}

impl RuleSet {
    /// 从已加载规则构造（按 source 优先级排序）
    pub fn from_loaded(rules: Vec<LoadedRule>) -> Self {
        let mut set = Self::default();
        for r in rules {
            let behavior = r.behavior;
            let rule = PermissionRule {
                source: r.source,
                behavior,
                value: r.value,
            };
            set.group_mut(behavior).push(rule);
        }
        // 各组按优先级降序（Session > Project > Global）
        for g in [&mut set.allow, &mut set.deny, &mut set.ask] {
            g.sort_by(|a, b| b.source.priority().cmp(&a.source.priority()));
        }
        set
    }

    fn group(&self, b: Behavior) -> &Vec<PermissionRule> {
        match b {
            Behavior::Allow => &self.allow,
            Behavior::Deny => &self.deny,
            Behavior::Ask => &self.ask,
        }
    }

    fn group_mut(&mut self, b: Behavior) -> &mut Vec<PermissionRule> {
        match b {
            Behavior::Allow => &mut self.allow,
            Behavior::Deny => &mut self.deny,
            Behavior::Ask => &mut self.ask,
        }
    }

    /// 找匹配的最高优先级规则（组内已排序，第一个匹配即最高优先级）
    fn find_match(&self, m: &RuleMatcher<'_>, behavior: Behavior) -> Option<&PermissionRule> {
        self.group(behavior).iter().find(|r| m.matches(r))
    }

    /// 追加 Session 规则（最高优先级，插组首；去重）
    pub fn add_session(&mut self, value: RuleValue, behavior: Behavior) {
        let group = self.group_mut(behavior);
        group.retain(|r| r.value != value);
        group.insert(
            0,
            PermissionRule {
                source: RuleSource::Session,
                behavior,
                value,
            },
        );
    }

    /// 移除指定 source 的规则
    pub fn remove(&mut self, source: RuleSource, value: &RuleValue, behavior: Behavior) {
        self.group_mut(behavior)
            .retain(|r| !(r.source == source && r.value == *value));
    }
}

// ─── PermissionEngine ──────────────────────────────────────────

/// 权限引擎 — 替代旧 `PermissionGate`，持有模式、规则集与工作目录
pub struct PermissionEngine {
    mode: PermissionMode,
    rules: RuleSet,
    working_dirs: Vec<PathBuf>,
}

impl PermissionEngine {
    /// 从工作目录加载 Global + Project 配置构造
    pub fn new(working_dir: &Path) -> Self {
        let global = global_config_path()
            .map(|p| PermissionConfig::load(&p))
            .unwrap_or_default();
        let project = PermissionConfig::load(&project_config_path(working_dir));

        let mut loaded = Vec::new();
        loaded.extend(global.to_rules(RuleSource::Global));
        loaded.extend(project.to_rules(RuleSource::Project));

        // 工作目录：当前目录 + 配置追加目录，全部 canonicalize（与 safety 层 starts_with 对齐）
        let mut dirs = vec![working_dir.to_path_buf()];
        dirs.extend(global.additional_dirs());
        dirs.extend(project.additional_dirs());
        let working_dirs: Vec<PathBuf> = dirs
            .into_iter()
            .filter_map(|d| d.canonicalize().ok())
            .collect();

        // 模式：Project 覆盖 Global，默认 Default
        let mode = project.mode.or(global.mode).unwrap_or_default();

        Self {
            mode,
            rules: RuleSet::from_loaded(loaded),
            working_dirs,
        }
    }

    /// 用显式配置构造（测试 / 注入用）
    pub fn with_config(mode: PermissionMode, rules: RuleSet, working_dirs: Vec<PathBuf>) -> Self {
        Self { mode, rules, working_dirs }
    }

    pub fn mode(&self) -> PermissionMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: PermissionMode) {
        self.mode = mode;
    }

    /// 核心决策入口 — 对照 `hasPermissionsToUseToolInner`
    pub fn check(&mut self, call: &ToolCall<'_>) -> Decision {
        let matcher = RuleMatcher {
            tool_name: call.name,
            path: call.path.as_deref(),
            command: call.command.as_deref(),
        };

        // Step 0: 工具自身检查（Bash 命令分类等）。bypass-immune 的 deny/ask 在此穿透。
        if let Some(d) = &call.tool_decision {
            if matches!(d.behavior(), Behavior::Deny | Behavior::Ask) {
                return d.clone();
            }
        }

        // ── bypass-immune 三道防线 ──

        // 1d. deny 规则 → Deny
        if let Some(rule) = self.rules.find_match(&matcher, Behavior::Deny) {
            return Decision::Deny {
                message: format!("{} 被 deny 规则拒绝", call.name),
                reason: DecisionReason::Rule { rule: rule.clone() },
            };
        }

        // 1f. content-specific ask 规则 → Ask
        if let Some(rule) = self.rules.find_match(&matcher, Behavior::Ask) {
            return Decision::Ask {
                message: format!("{} 匹配 ask 规则，需确认", call.name),
                reason: DecisionReason::Rule { rule: rule.clone() },
                suggestions: Vec::new(),
            };
        }

        // 1g. 危险路径 safetyCheck → Ask（bypass-immune 核心）
        if let Some(path) = &call.path {
            if let Some(reason) = check_path_safety(path) {
                return Decision::Ask {
                    message: format!("⚠ 危险路径，需手动确认：{}", reason),
                    reason: DecisionReason::SafetyCheck { reason: reason.to_string() },
                    suggestions: Vec::new(),
                };
            }
        }

        // ── 以下 Bypass 模式才跳过（在 2a 处直接 Allow）──

        // 2a. Bypass → Allow
        if self.mode == PermissionMode::Bypass {
            return Decision::Allow {
                reason: DecisionReason::Mode { mode: PermissionMode::Bypass },
            };
        }

        // 2b. Plan：只读规划 —— 读操作 Allow，写操作 Deny（规划阶段不改文件）
        if self.mode == PermissionMode::Plan {
            if call.is_read_only {
                return Decision::Allow {
                    reason: DecisionReason::Mode { mode: PermissionMode::Plan },
                };
            }
            return Decision::Deny {
                message: format!("{} 在 Plan 模式被拒绝（只读规划，退出 Plan 后执行）", call.name),
                reason: DecisionReason::Mode { mode: PermissionMode::Plan },
            };
        }

        // 2b. AcceptEdits + 工作区内写（非只读）→ Allow
        if self.mode == PermissionMode::AcceptEdits && !call.is_read_only {
            if let Some(path) = &call.path {
                if path_in_working_dirs(path, &self.working_dirs) {
                    return Decision::Allow {
                        reason: DecisionReason::Mode { mode: PermissionMode::AcceptEdits },
                    };
                }
            }
        }

        // 3. allow 规则 → Allow
        if let Some(rule) = self.rules.find_match(&matcher, Behavior::Allow) {
            return Decision::Allow {
                reason: DecisionReason::Rule { rule: rule.clone() },
            };
        }

        // 4. 默认 fail-closed → Ask
        let suggestions = self.generate_suggestions(call);
        Decision::Ask {
            message: format!("Wem 请求使用 {}，尚未授权", call.name),
            reason: if self.is_outside_working_dir(call) {
                DecisionReason::WorkingDir {
                    reason: "路径在允许的工作目录之外".to_string(),
                }
            } else {
                DecisionReason::Default
            },
            suggestions,
        }
    }

    /// 是否在工作目录外（用于 DecisionReason::WorkingDir）
    fn is_outside_working_dir(&self, call: &ToolCall<'_>) -> bool {
        if let Some(path) = &call.path {
            return !path_in_working_dirs(path, &self.working_dirs);
        }
        false
    }

    /// 生成"始终允许"的快捷建议（UI 据此提供选项）
    fn generate_suggestions(&self, call: &ToolCall<'_>) -> Vec<RuleUpdate> {
        let mut out = Vec::new();
        // 建议精确规则（路径工具建议精确路径，命令工具建议精确命令，其余 tool-wide）
        let rule_value = if let Some(path) = &call.path {
            RuleValue::with_content(call.name, path.to_string_lossy())
        } else if let Some(cmd) = &call.command {
            RuleValue::with_content(call.name, cmd)
        } else {
            RuleValue::tool(call.name)
        };
        out.push(RuleUpdate::AddRules {
            destination: RuleSource::Session,
            rules: vec![rule_value],
            behavior: Behavior::Allow,
        });
        out
    }

    /// 应用用户审批决定（弹窗选择）
    pub fn apply_approval(&mut self, dec: &ApprovalDecision) {
        match dec {
            ApprovalDecision::AllowAlways { rule } => {
                self.rules.add_session(rule.clone(), Behavior::Allow);
            }
            ApprovalDecision::DenyAlways { rule } => {
                self.rules.add_session(rule.clone(), Behavior::Deny);
            }
            ApprovalDecision::AllowOnce | ApprovalDecision::Deny => { /* 不落规则 */ }
        }
    }

    /// 应用规则更新（SetMode / AddRules / RemoveRules）
    /// 注：Session 规则即时生效；Global/Project 落盘为 P2（规则管理 UI）
    pub fn apply_rule_update(&mut self, update: &RuleUpdate) {
        match update {
            RuleUpdate::SetMode { mode, .. } => self.mode = *mode,
            RuleUpdate::AddRules { destination, rules, behavior } => {
                if *destination == RuleSource::Session {
                    for r in rules {
                        self.rules.add_session(r.clone(), *behavior);
                    }
                }
            }
            RuleUpdate::RemoveRules { destination, rules, behavior } => {
                if *destination == RuleSource::Session {
                    for r in rules {
                        self.rules.remove(RuleSource::Session, r, *behavior);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call_read(path: &str) -> ToolCall<'_> {
        ToolCall {
            name: "file_read",
            path: Some(PathBuf::from(path)),
            command: None,
            is_read_only: true,
            tool_decision: None,
        }
    }

    fn call_bash(cmd: &str) -> ToolCall<'_> {
        ToolCall {
            name: "shell_exec",
            path: None,
            command: Some(cmd.to_string()),
            is_read_only: false,
            tool_decision: None,
        }
    }

    #[test]
    fn deny_overrides_bypass() {
        let mut rules = RuleSet::default();
        rules.add_session(
            RuleValue::with_content("shell_exec", "rm -rf:*"),
            Behavior::Deny,
        );
        let mut eng = PermissionEngine::with_config(PermissionMode::Bypass, rules, vec![]);
        // rm -rf 被 deny，即使 bypass 也 Deny
        assert!(matches!(
            eng.check(&call_bash("rm -rf /tmp/x")),
            Decision::Deny { .. }
        ));
        // 非 rm 命令在 bypass 下 Allow
        assert!(matches!(eng.check(&call_bash("ls")), Decision::Allow { .. }));
    }

    #[test]
    fn dangerous_path_bypass_immune() {
        let mut eng = PermissionEngine::with_config(PermissionMode::Bypass, RuleSet::default(), vec![]);
        // wem.toml 即使 bypass 也 Ask
        assert!(matches!(
            eng.check(&call_read("wem.toml")),
            Decision::Ask { .. }
        ));
        // .git/config 同理
        assert!(matches!(
            eng.check(&call_read(".git/config")),
            Decision::Ask { .. }
        ));
    }

    #[test]
    fn default_fail_closed() {
        let mut eng = PermissionEngine::with_config(
            PermissionMode::Default,
            RuleSet::default(),
            vec![PathBuf::from("/tmp/proj")],
        );
        // 无规则匹配 → Ask
        assert!(matches!(
            eng.check(&call_read("/tmp/proj/src/main.rs")),
            Decision::Ask { .. }
        ));
    }

    #[test]
    fn accept_edits_in_working_dir() {
        let mut eng = PermissionEngine::with_config(
            PermissionMode::AcceptEdits,
            RuleSet::default(),
            vec![PathBuf::from("/tmp/proj")],
        );
        // 工作区内写 → Allow（FileWrite 模拟）
        let call = ToolCall {
            name: "file_write",
            path: Some(PathBuf::from("/tmp/proj/src/a.rs")),
            command: None,
            is_read_only: false,
            tool_decision: None,
        };
        assert!(matches!(eng.check(&call), Decision::Allow { .. }));
    }

    #[test]
    fn allow_always_persists() {
        let mut eng = PermissionEngine::with_config(
            PermissionMode::Default,
            RuleSet::default(),
            vec![PathBuf::from("/tmp/proj")],
        );
        // 首次 Ask
        assert!(matches!(eng.check(&call_bash("npm run dev")), Decision::Ask { .. }));
        // 用户选"始终允许 shell_exec(npm run:*)"
        eng.apply_approval(&ApprovalDecision::AllowAlways {
            rule: RuleValue::with_content("shell_exec", "npm run:*"),
        });
        // 再次 → Allow
        assert!(matches!(eng.check(&call_bash("npm run dev")), Decision::Allow { .. }));
    }
}
