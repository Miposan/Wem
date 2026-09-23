//! PermissionEngine — 权限引擎实现
//!
//! 决策流（check 方法）：工具自检 → deny 规则 → ask 规则 → 安全检查
//! → bypass/acceptEdits → allow 规则 → 默认 Ask。

use std::path::{Path, PathBuf};

use wem_protocol::permission::{Behavior, PermissionMode, PermissionRule, RuleSource, RuleValue};
use wem_protocol::permission::{ApprovalDecision, Decision, DecisionReason, RuleUpdate};

use super::config::{global_config_path, project_config_path, LoadedRule, PermissionConfig};
use super::rule::{command_matches, path_matches};
use super::safety::check_path_safety;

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

/// 规则集 — 只维护 deny/ask 两组（bypass 模式下 allow 规则无增量，不存储）。
/// 组内按 source 优先级降序（Session 在前）。
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct RuleSet {
    deny: Vec<PermissionRule>,
    ask: Vec<PermissionRule>,
}

impl RuleSet {
    /// 从已加载规则构造（按 source 优先级排序）。
    /// allow 规则在 bypass 模型下无增量效果（默认已全放行），加载时直接丢弃。
    pub fn from_loaded(rules: Vec<LoadedRule>) -> Self {
        let mut set = Self::default();
        for r in rules {
            let rule = PermissionRule {
                source: r.source,
                behavior: r.behavior,
                value: r.value,
            };
            match r.behavior {
                Behavior::Deny => set.deny.push(rule),
                Behavior::Ask => set.ask.push(rule),
                Behavior::Allow => {} // bypass 默认放行，allow 规则无增量
            }
        }
        // 各组按优先级降序（Session > Project > Global）
        for g in [&mut set.deny, &mut set.ask] {
            g.sort_by_key(|r| std::cmp::Reverse(r.source.priority()));
        }
        set
    }

    /// 找匹配的最高优先级规则（组内已排序，第一个匹配即最高优先级）。
    /// allow 规则不查询（bypass 默认放行）。
    fn find_match(&self, m: &RuleMatcher<'_>, behavior: Behavior) -> Option<&PermissionRule> {
        let group = match behavior {
            Behavior::Deny => &self.deny,
            Behavior::Ask => &self.ask,
            Behavior::Allow => return None,
        };
        group.iter().find(|r| m.matches(r))
    }

    /// 追加 Session 规则（最高优先级，插组首；去重）。allow 规则忽略。
    pub fn add_session(&mut self, value: RuleValue, behavior: Behavior) {
        let group = match behavior {
            Behavior::Deny => &mut self.deny,
            Behavior::Ask => &mut self.ask,
            Behavior::Allow => return,
        };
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

    /// 移除指定 source 的规则。allow 规则忽略。
    pub fn remove(&mut self, source: RuleSource, value: &RuleValue, behavior: Behavior) {
        match behavior {
            Behavior::Deny => &mut self.deny,
            Behavior::Ask => &mut self.ask,
            Behavior::Allow => return,
        }
        .retain(|r| !(r.source == source && r.value == *value));
    }

    /// 全部规则快照（deny 组在前、ask 组在后；组内 source 优先级降序）。
    /// /permissions 命令经 RPC 透传给前端展示。
    pub fn list(&self) -> Vec<PermissionRule> {
        self.deny.iter().chain(self.ask.iter()).cloned().collect()
    }
}

// ─── PermissionEngine ──────────────────────────────────────────

/// 权限引擎 — 持有模式与规则集（bypass 模型：deny/ask 黑名单 + 危险路径拦截）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PermissionEngine {
    mode: PermissionMode,
    rules: RuleSet,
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

        // 模式：Project 覆盖 Global，默认 Bypass
        let mode = project.mode.or(global.mode).unwrap_or_default();

        Self {
            mode,
            rules: RuleSet::from_loaded(loaded),
        }
    }

    /// 用显式配置构造（测试 / 注入用）
    pub fn with_config(mode: PermissionMode, rules: RuleSet) -> Self {
        Self { mode, rules }
    }

    pub fn mode(&self) -> PermissionMode {
        self.mode
    }

    /// 规则快照（/permissions 展示用；deny 组在前）
    pub fn list_rules(&self) -> Vec<PermissionRule> {
        self.rules.list()
    }

    /// 核心决策入口 — 对照 hasPermissionsToUseToolInner
    pub fn check(&mut self, call: &ToolCall<'_>) -> Decision {
        let matcher = RuleMatcher {
            tool_name: call.name,
            path: call.path.as_deref(),
            command: call.command.as_deref(),
        };

        // Step 0: 工具自身检查（Bash 命令分类等）。bypass-immune 的 deny/ask 在此穿透。
        if let Some(d) = &call.tool_decision
            && matches!(d.behavior(), Behavior::Deny | Behavior::Ask) {
                return d.clone();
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
        if let Some(path) = &call.path
            && let Some(reason) = check_path_safety(path) {
                return Decision::Ask {
                    message: format!("⚠ 危险路径，需手动确认：{}", reason),
                    reason: DecisionReason::SafetyCheck { reason: reason.to_string() },
                    suggestions: Vec::new(),
                };
            }

        // ── 未命中任何 bypass-immune 拦截 → 放行（bypass 全自动模式）──

        Decision::Allow {
            reason: DecisionReason::Mode { mode: PermissionMode::Bypass },
        }
    }

    /// 应用用户审批决定（弹窗选择）
    pub fn apply_approval(&mut self, dec: &ApprovalDecision) {
        match dec {
            // AllowAlways 在 bypass 模型下无增量（默认已放行），等价 AllowOnce：不落规则
            ApprovalDecision::DenyAlways { rule } => {
                self.rules.add_session(rule.clone(), Behavior::Deny);
            }
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways { .. } | ApprovalDecision::Deny => {
                /* 不落规则 */
            }
        }
    }

    /// 应用规则更新（SetMode / AddRules / RemoveRules）
    /// 注：Session 规则即时生效；Global/Project 落盘为 P2（规则管理 UI）
    pub fn apply_rule_update(&mut self, update: &RuleUpdate) {
        match update {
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

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_rules_deny_first_then_ask_session_priority() {
        // list 输出：deny 组在前、ask 组在后；组内 Session > Project > Global
        let mut set = RuleSet::from_loaded(vec![
            LoadedRule { source: RuleSource::Global, behavior: Behavior::Ask, value: RuleValue::tool("shell_exec") },
            LoadedRule { source: RuleSource::Project, behavior: Behavior::Deny, value: RuleValue::tool("file_write") },
        ]);
        // 会话内落一条 deny（应插 deny 组首）
        set.add_session(RuleValue::with_content("shell_exec", "rm -rf:*"), Behavior::Deny);
        let engine = PermissionEngine::with_config(Default::default(), set);

        let rules = engine.list_rules();
        assert_eq!(rules.len(), 3);
        assert_eq!(rules[0].value.tool_name, "shell_exec"); // Session deny 最前
        assert_eq!(rules[0].source, RuleSource::Session);
        assert_eq!(rules[1].value.tool_name, "file_write"); // Project deny
        assert_eq!(rules[2].behavior, Behavior::Ask); // ask 组在后
    }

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
        let mut eng = PermissionEngine::with_config(PermissionMode::Bypass, rules);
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
        let mut eng = PermissionEngine::with_config(PermissionMode::Bypass, RuleSet::default());
        // wem.json 即使 bypass 也 Ask
        assert!(matches!(
            eng.check(&call_read("wem.json")),
            Decision::Ask { .. }
        ));
        // .git/config 同理
        assert!(matches!(
            eng.check(&call_read(".git/config")),
            Decision::Ask { .. }
        ));
    }

    #[test]
    fn bypass_allows_unmatched() {
        let mut eng = PermissionEngine::with_config(
            PermissionMode::Bypass,
            RuleSet::default(),
        );
        // Bypass：无规则匹配 → 直接 Allow（不弹确认）
        assert!(matches!(
            eng.check(&call_read("/tmp/proj/src/main.rs")),
            Decision::Allow { .. }
        ));
    }

    #[test]
    fn ask_rules_still_intercept_in_bypass() {
        let mut eng = PermissionEngine::with_config(
            PermissionMode::Bypass,
            RuleSet::default(),
        );
        // Bypass：无规则 → Allow
        assert!(matches!(eng.check(&call_bash("npm run dev")), Decision::Allow { .. }));
        // 加 ask 规则 → 仍 Ask（bypass-immune：Bypass 也不跳过 ask 规则）
        eng.apply_rule_update(&RuleUpdate::AddRules {
            destination: RuleSource::Session,
            rules: vec![RuleValue::with_content("shell_exec", "npm run:*")],
            behavior: Behavior::Ask,
        });
        assert!(matches!(eng.check(&call_bash("npm run dev")), Decision::Ask { .. }));
    }
}
