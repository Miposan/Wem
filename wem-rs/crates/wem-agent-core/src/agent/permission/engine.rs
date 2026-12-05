//! PermissionEngine — 权限引擎实现
//!
//! 判定链（check 方法，顺序是不变量）：
//! 合并风险结论中的 Forbid → deny → 免打扰短路放行 → Session allow → ask → 危险路径 →
//! 合并风险结论中的 Confirm → 默认放行。
//!

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::config::{
    LoadedRule, PermissionConfig, PermissionConfigError, folder_config_path, global_config_path,
};
use super::danger::confirm_for;
use super::decision::{ApprovalDecision, Clearance, DecisionReason, RuleUpdate};
use super::rule::{Behavior, PermissionRule, RuleSource, RuleValue, command_matches, path_matches};
use super::safety::check_path_safety;
use super::verdict::ToolVerdict;

/// 权限快照（/permissions 展示）：规则 + 免打扰开关一并返回。
/// bypass 是引擎级状态而非规则，放进同一份快照是为了让界面用一次请求
/// 就能回答「为什么没问我权限」——分两次取会让两个事实在显示上打架
#[derive(Debug, Clone)]
pub struct PermissionSnapshot {
    /// 免打扰：跳 Ask（ask 规则 / 危险路径 / 危险命令），deny 与 Forbid 仍生效
    pub bypass: bool,
    /// 规则快照（deny 组在前，组内 Session > Folder > Global）
    pub rules: Vec<PermissionRule>,
}

// ─── 决策输出 ─────────────────────────────────────────────────

/// 引擎 check() 的返回值：这次调用放不放行、为什么。出线的是它携带的
/// DecisionReason 与 RuleUpdate（随 PermissionRequired 事件与审批快照走），
/// 决策本身只在进程内传递
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
pub enum Decision {
    Allow {
        reason: DecisionReason,
        /// 放行凭据：执行上下文（ToolContext）的构造前提，只有本引擎能签发。
        /// 出线不需要它，所以序列化时跳过
        #[serde(skip)]
        clearance: Clearance,
    },
    Ask {
        message: String,
        reason: DecisionReason,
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
}

/// 检查引擎的输入事实。执行器负责提取，权限引擎负责解释和裁决。
pub struct ToolFacts<'a> {
    pub name: &'a str,
    /// 要碰的路径（FsTool::path_targets，已按会话工作目录解析为绝对路径）
    pub paths: &'a [PathBuf],
    /// 要跑的命令（ShellTool::command_target）
    pub command: Option<&'a str>,
    /// 外部来源给出的风险提示；只能收紧，不能放宽规则
    pub provider_verdict: Option<ToolVerdict>,
}

/// 合并动态命令识别与来源提示。Forbid 是最保守结论；同档时动态命令
/// 识别优先，因为它绑定本次调用的具体参数。
fn combined_verdict(call: &ToolFacts<'_>) -> Option<ToolVerdict> {
    let command_verdict = call.command.and_then(confirm_for);
    let provider_verdict = call.provider_verdict.clone();
    if matches!(provider_verdict, Some(ToolVerdict::Forbid { .. })) {
        provider_verdict
    } else {
        command_verdict.or(provider_verdict)
    }
}

// ─── RuleSet ───────────────────────────────────────────────────

/// 规则匹配器（持有本次调用的 path/command，供 RuleSet 匹配判断）
struct RuleMatcher<'a> {
    tool_name: &'a str,
    paths: &'a [PathBuf],
    command: Option<&'a str>,
    working_dir: &'a Path,
}

impl<'a> RuleMatcher<'a> {
    fn matches(&self, rule: &PermissionRule) -> bool {
        if rule.value.tool_name != self.tool_name {
            return false;
        }
        match &rule.value.rule_content {
            None => true, // tool-wide 匹配所有
            Some(content) => {
                if let Some(cmd) = self.command {
                    command_matches(content, cmd)
                } else if !self.paths.is_empty() {
                    self.paths
                        .iter()
                        .any(|path| path_matches(content, path.as_path(), self.working_dir))
                } else {
                    false
                }
            }
        }
    }

    /// 本次调用对应某条规则的具体值（「以后都允许」建议的载体）。
    fn suggested_value(&self, rule: &PermissionRule) -> RuleValue {
        if let Some(cmd) = self.command {
            RuleValue::with_content(self.tool_name, cmd)
        } else if let Some(content) = &rule.value.rule_content {
            self.paths
                .iter()
                .find(|path| path_matches(content, path.as_path(), self.working_dir))
                .map(|path| RuleValue::with_content(self.tool_name, path.to_string_lossy()))
                .unwrap_or_else(|| rule.value.clone())
        } else {
            RuleValue::tool(self.tool_name)
        }
    }
}

/// 规则集 — deny / ask / allow 三组。
/// allow 组豁免合并风险结论中的 Confirm 档（「以后都允许」落的规则），
/// 不豁免 deny、ask 规则和危险路径。组内按 source 优先级降序（Session 在前）。
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct RuleSet {
    deny: Vec<PermissionRule>,
    ask: Vec<PermissionRule>,
    allow: Vec<PermissionRule>,
}

impl RuleSet {
    /// 从已加载规则构造（按 source 优先级排序）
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
                Behavior::Allow => set.allow.push(rule),
            }
        }
        // 各组按优先级降序（Session > Folder > Global）
        for g in [&mut set.deny, &mut set.ask, &mut set.allow] {
            g.sort_by_key(|r| std::cmp::Reverse(r.source.priority()));
        }
        set
    }

    fn group(&self, behavior: Behavior) -> &Vec<PermissionRule> {
        match behavior {
            Behavior::Deny => &self.deny,
            Behavior::Ask => &self.ask,
            Behavior::Allow => &self.allow,
        }
    }

    fn group_mut(&mut self, behavior: Behavior) -> &mut Vec<PermissionRule> {
        match behavior {
            Behavior::Deny => &mut self.deny,
            Behavior::Ask => &mut self.ask,
            Behavior::Allow => &mut self.allow,
        }
    }

    /// 找匹配的最高优先级规则（组内已排序，第一个匹配即最高优先级）
    fn find_match(&self, m: &RuleMatcher<'_>, behavior: Behavior) -> Option<&PermissionRule> {
        self.group(behavior).iter().find(|r| m.matches(r))
    }

    /// 本次调用的全部路径都被同一组运行时 allow 规则覆盖才返回规则。
    /// 无路径调用（命令/普通工具）退化为普通单次匹配。
    fn find_full_runtime_allow(&self, call: &RuleMatcher<'_>) -> Option<&PermissionRule> {
        if call.paths.is_empty() {
            return self
                .group(Behavior::Allow)
                .iter()
                .find(|rule| rule.source == RuleSource::Session && call.matches(rule));
        }
        let mut covering = None;
        for path in call.paths {
            let one = RuleMatcher {
                tool_name: call.tool_name,
                paths: std::slice::from_ref(path),
                command: call.command,
                working_dir: call.working_dir,
            };
            let rule = self
                .group(Behavior::Allow)
                .iter()
                .find(|rule| rule.source == RuleSource::Session && one.matches(rule))?;
            covering.get_or_insert(rule);
        }
        covering
    }

    /// 追加运行时规则（审批沉淀，最高优先级，插组首；去重）
    pub fn add_runtime(&mut self, value: RuleValue, behavior: Behavior) {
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

    pub fn remove(&mut self, source: RuleSource, value: &RuleValue, behavior: Behavior) {
        self.group_mut(behavior)
            .retain(|r| !(r.source == source && r.value == *value));
    }

    /// 全部规则快照（deny、ask、allow 组依次；组内 source 优先级降序）。
    /// /permissions 命令经 RPC 透传给前端展示。
    pub fn list(&self) -> Vec<PermissionRule> {
        self.deny
            .iter()
            .chain(self.ask.iter())
            .chain(self.allow.iter())
            .cloned()
            .collect()
    }
}

// ─── PermissionEngine ──────────────────────────────────────────

/// 权限引擎 — 持有规则集与免打扰开关。模型是「缺省放行」：没命中任何
/// 收紧项就放行；收紧项 = deny 规则 / ask 规则 / 危险路径 / 危险命令，
/// 免打扰开关跳过其中所有 Ask（deny 与工具级 Forbid 不受影响）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PermissionEngine {
    rules: RuleSet,
    /// 路径规则和工具事实共享的规范工作空间。工具给出的是按此目录解析后的
    /// 绝对路径；相对规则必须在这里先转成同一工作空间再匹配。
    working_dir: PathBuf,
    /// 加载失败的配置。非空时引擎 fail-closed，拒绝所有工具调用。
    #[serde(default)]
    config_errors: Vec<PermissionConfigError>,
    /// 免打扰：true 时跳过一切 Ask（ask 规则 / 危险路径 / 危险命令），
    /// deny 与 Forbid 仍生效。Global/Folder 配置任一处为 true 即生效
    #[serde(default)]
    bypass: bool,
    /// 产品自己的配置文件名（含密钥那类）：碰到就问，与通用危险名单同等对待。
    /// 内核不认识配置文件叫什么，由装配时交给引擎
    #[serde(default)]
    sensitive_files: Vec<String>,
}

impl PermissionEngine {
    /// 从工作目录加载 Global + Folder 配置构造；sensitive_files 是产品的配置文件名
    pub fn new(working_dir: &Path, sensitive_files: Vec<String>) -> Self {
        let mut config_errors = Vec::new();
        let global = global_config_path()
            .map(|path| match PermissionConfig::load(&path) {
                Ok(config) => config,
                Err(error) => {
                    tracing::error!(error = %error, "全局权限配置加载失败");
                    config_errors.push(error);
                    PermissionConfig::default()
                }
            })
            .unwrap_or_default();
        let folder = match PermissionConfig::load(&folder_config_path(working_dir)) {
            Ok(config) => config,
            Err(error) => {
                tracing::error!(error = %error, "文件夹权限配置加载失败");
                config_errors.push(error);
                PermissionConfig::default()
            }
        };

        let mut loaded = Vec::new();
        loaded.extend(global.to_rules(RuleSource::Global));
        loaded.extend(folder.to_rules(RuleSource::Folder));

        // 任一层写了 bypass 即免打扰（两层是「个人默认 + 文件夹覆盖」，bypass
        // 只有开/关，文件夹想开就开——不存在「被全局关掉」的场景）。
        // 注意这是宽松方向的合并：文件夹文件由仓库内容控制，克隆来的第三方
        // 仓库也能替用户打开免打扰——所以开了要留一条警告痕迹
        let bypass = global.bypass || folder.bypass;
        if bypass {
            tracing::warn!(
                working_dir = %working_dir.display(),
                "权限免打扰（bypass）已开启：ask 规则 / 危险路径 / 危险命令不再询问；deny 规则仍生效"
            );
        }
        Self::from_parts(
            RuleSet::from_loaded(loaded),
            working_dir,
            config_errors,
            bypass,
            sensitive_files,
        )
    }

    /// 用显式规则集构造，只给测试：不带产品配置文件名（要验它就经 from_parts 给）。
    /// 不给生产留「忘了交清单」的默认入口——那等于把文件名又写回内核
    #[cfg(test)]
    pub fn with_rules(rules: RuleSet, bypass: bool) -> Self {
        Self::from_parts(rules, Path::new("."), Vec::new(), bypass, Vec::new())
    }

    fn from_parts(
        rules: RuleSet,
        working_dir: &Path,
        config_errors: Vec<PermissionConfigError>,
        bypass: bool,
        sensitive_files: Vec<String>,
    ) -> Self {
        Self {
            rules,
            working_dir: working_dir.to_path_buf(),
            config_errors,
            bypass,
            sensitive_files,
        }
    }

    /// 权限快照（/permissions 展示用）：规则（deny 组在前）+ 免打扰开关
    pub fn snapshot(&self) -> PermissionSnapshot {
        PermissionSnapshot {
            bypass: self.bypass,
            rules: self.rules.list(),
        }
    }

    /// 权限配置读取/解析错误。调用方应展示给用户；非空时 check 会拒绝。
    pub fn config_errors(&self) -> &[PermissionConfigError] {
        &self.config_errors
    }

    /// 核心决策入口。链序见模块注释；每一步只能收紧，没有「放行并跳过」。
    pub fn check(&mut self, call: &ToolFacts<'_>) -> Decision {
        let matcher = RuleMatcher {
            tool_name: call.name,
            paths: call.paths,
            command: call.command,
            working_dir: &self.working_dir,
        };
        let verdict = combined_verdict(call);

        // 配置损坏时无法证明 deny/ask 名单完整，必须拒绝全部工具调用。
        // 错误留在引擎里供 /permissions 或启动日志展示，不静默降级为空规则。
        if !self.config_errors.is_empty() {
            let detail = self
                .config_errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            return Decision::Deny {
                message: format!("权限配置加载失败，已拒绝全部工具调用：{detail}"),
                reason: DecisionReason::Default,
            };
        }

        // 1. 工具 Forbid：硬阻断，任何规则豁免不了
        if let Some(ToolVerdict::Forbid { reason }) = &verdict {
            return Decision::Deny {
                message: reason.clone(),
                reason: DecisionReason::Default,
            };
        }

        // 2. deny 规则 → Deny
        if let Some(rule) = self.rules.find_match(&matcher, Behavior::Deny) {
            return Decision::Deny {
                message: format!("{} 被 deny 规则拒绝", call.name),
                reason: DecisionReason::Rule { rule: rule.clone() },
            };
        }

        // 2.5 免打扰（bypass）：跳过 ask 规则 / 危险路径 / 危险命令，
        // 直接放行。deny 与 Forbid 在上面已经生效——bypass 解决「被打扰」，
        // 不是「无约束」；放行原因单列 Bypass，日志里能与「没命中规则」区分
        if self.bypass {
            return Decision::Allow {
                reason: DecisionReason::Bypass,
                clearance: Clearance::grant(),
            };
        }

        // 3. 运行时 allow 豁免：allow 压在 ask 与危险路径之前——只认
        // 运行时层（Global/Folder 的 allow 加载时已丢弃：缺省放行模型下
        // 没有「常驻 allow」的意义）。用户对某命令/某路径「以后都允许」一次，
        // 本作用域内不再打扰
        if let Some(rule) = self.rules.find_full_runtime_allow(&matcher) {
            return Decision::Allow {
                reason: DecisionReason::Rule { rule: rule.clone() },
                clearance: Clearance::grant(),
            };
        }

        // 4. ask 规则 → Ask（带「以后都允许」建议——审批浮层的 a 键由此可用）
        if let Some(rule) = self.rules.find_match(&matcher, Behavior::Ask) {
            return Decision::Ask {
                message: format!("{} 匹配 ask 规则，需确认", call.name),
                reason: DecisionReason::Rule { rule: rule.clone() },
                suggestions: vec![RuleUpdate::AddRules {
                    destination: RuleSource::Session,
                    rules: vec![matcher.suggested_value(rule)],
                    behavior: Behavior::Allow,
                }],
            };
        }

        // 5. 危险路径：任何一条路径命中即 Ask。免打扰开着时走不到这里
        //（2.5 已放行）——它挡的是「没开免打扰的日常会话」。建议只豁免
        // 命中的那条路径本身（精确到路径，不放宽整个工具）
        for path in call.paths {
            if let Some(reason) = check_path_safety(path, &self.sensitive_files) {
                return Decision::Ask {
                    message: format!("⚠ 危险路径，需手动确认：{}", reason),
                    reason: DecisionReason::SafetyCheck {
                        reason: reason.to_string(),
                    },
                    suggestions: vec![RuleUpdate::AddRules {
                        destination: RuleSource::Session,
                        rules: vec![RuleValue::with_content(call.name, path.to_string_lossy())],
                        behavior: Behavior::Allow,
                    }],
                };
            }
        }

        // 6-7. 工具 Confirm：allow 规则命中其豁免键则跳过，否则询问
        if let Some(ToolVerdict::Confirm { reason, allow_key }) = &verdict {
            let allow_rule = PermissionRule {
                source: RuleSource::Session, // 占位：匹配只看 value
                behavior: Behavior::Allow,
                value: RuleValue::with_content(call.name, allow_key),
            };
            if matcher.matches(&allow_rule)
                && self
                    .rules
                    .find_match(&matcher, Behavior::Allow)
                    .is_some_and(|r| r.value == allow_rule.value)
            {
                return Decision::Allow {
                    reason: DecisionReason::Rule { rule: allow_rule },
                    clearance: Clearance::grant(),
                };
            }
            return Decision::Ask {
                message: format!("⚠ 危险命令，需确认：{reason}"),
                reason: DecisionReason::SafetyCheck {
                    reason: reason.clone(),
                },
                suggestions: vec![RuleUpdate::AddRules {
                    destination: RuleSource::Session,
                    rules: vec![RuleValue::with_content(call.name, allow_key)],
                    behavior: Behavior::Allow,
                }],
            };
        }

        // 8. 未命中任何拦截 → 放行（缺省放行：规则表达一切，无模式开关）
        Decision::Allow {
            reason: DecisionReason::Default,
            clearance: Clearance::grant(),
        }
    }

    /// 应用用户审批决定（弹窗选择）。
    /// DenyAlways 落 Session deny；AllowAlways 落 Session allow（豁免同键 Confirm）。
    ///
    /// 返回值是放行凭据：用户点头就是一次放行，凭据同样由本引擎签发（见
    /// Clearance）。拒绝的四种档里只有允许的两档给出凭据。
    pub fn apply_approval(&mut self, dec: &ApprovalDecision) -> Option<Clearance> {
        match dec {
            ApprovalDecision::DenyAlways { rule } => {
                self.rules.add_runtime(rule.clone(), Behavior::Deny);
                None
            }
            ApprovalDecision::AllowAlways { rule } => {
                self.rules.add_runtime(rule.clone(), Behavior::Allow);
                Some(Clearance::grant())
            }
            ApprovalDecision::AllowOnce => Some(Clearance::grant()),
            ApprovalDecision::Deny => None,
        }
    }

    /// 应用规则更新（SetMode / AddRules / RemoveRules）
    /// 注：Session 规则即时生效；Global/Folder 落盘为 P2（规则管理 UI）
    pub fn apply_rule_update(&mut self, update: &RuleUpdate) {
        match update {
            RuleUpdate::AddRules {
                destination,
                rules,
                behavior,
            } => {
                if *destination == RuleSource::Session {
                    for r in rules {
                        self.rules.add_runtime(r.clone(), *behavior);
                    }
                }
            }
            RuleUpdate::RemoveRules {
                destination,
                rules,
                behavior,
            } => {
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
    fn list_rules_order_deny_ask_allow() {
        // list 输出：deny、ask、allow 组依次；组内 Session > Folder > Global
        let mut set = RuleSet::from_loaded(vec![
            LoadedRule {
                source: RuleSource::Global,
                behavior: Behavior::Ask,
                value: RuleValue::tool("shell_exec"),
            },
            LoadedRule {
                source: RuleSource::Folder,
                behavior: Behavior::Deny,
                value: RuleValue::tool("write_file"),
            },
        ]);
        set.add_runtime(
            RuleValue::with_content("shell_exec", "rm -rf:*"),
            Behavior::Deny,
        );
        set.add_runtime(
            RuleValue::with_content("shell_exec", "git push:*"),
            Behavior::Allow,
        );
        let engine = PermissionEngine::with_rules(set, false);

        let rules = engine.snapshot().rules;
        assert_eq!(rules.len(), 4);
        assert_eq!(rules[0].value.tool_name, "shell_exec"); // Session deny 最前
        assert_eq!(rules[0].source, RuleSource::Session);
        assert_eq!(rules[1].value.tool_name, "write_file"); // Folder deny
        assert_eq!(rules[2].behavior, Behavior::Ask); // ask 组在后
        assert_eq!(rules[3].behavior, Behavior::Allow); // allow 组最后
    }

    fn call_read(paths: &[PathBuf]) -> ToolFacts<'_> {
        ToolFacts {
            name: "read_file",
            paths,
            command: None,
            provider_verdict: None,
        }
    }

    fn call_bash(cmd: &str, provider_verdict: Option<ToolVerdict>) -> ToolFacts<'_> {
        ToolFacts {
            name: "shell_exec",
            paths: &[],
            command: Some(cmd),
            provider_verdict,
        }
    }

    fn confirm(key: &str) -> Option<ToolVerdict> {
        Some(ToolVerdict::Confirm {
            reason: "危险命令".into(),
            allow_key: key.into(),
        })
    }

    #[test]
    fn deny_overrides_everything() {
        let mut rules = RuleSet::default();
        rules.add_runtime(
            RuleValue::with_content("shell_exec", "rm -rf:*"),
            Behavior::Deny,
        );
        let mut eng = PermissionEngine::with_rules(rules, false);
        // rm -rf 被 deny（且优先于 Confirm 询问）
        assert!(matches!(
            eng.check(&call_bash("rm -rf /tmp/x", confirm("rm -rf:*"))),
            Decision::Deny { .. }
        ));
        // 非 rm 命令在 bypass 下 Allow
        assert!(matches!(
            eng.check(&call_bash("ls", None)),
            Decision::Allow { .. }
        ));
    }

    #[test]
    fn forbid_cannot_be_allowed() {
        let mut rules = RuleSet::default();
        // 即使落了 tool-wide allow 规则，Forbid 仍拒绝（硬阻断）
        rules.add_runtime(RuleValue::tool("shell_exec"), Behavior::Allow);
        let mut eng = PermissionEngine::with_rules(rules, false);
        let v = Some(ToolVerdict::Forbid {
            reason: "禁止".into(),
        });
        assert!(matches!(
            eng.check(&call_bash("anything", v)),
            Decision::Deny { .. }
        ));
    }

    #[test]
    fn config_error_fails_closed_and_is_exposed() {
        let error = PermissionConfigError {
            path: PathBuf::from(".wem/permissions.json"),
            message: "解析失败".into(),
        };
        let mut engine = PermissionEngine::from_parts(
            RuleSet::default(),
            Path::new("."),
            vec![error.clone()],
            false,
            Vec::new(),
        );
        assert_eq!(engine.config_errors(), std::slice::from_ref(&error));
        assert!(matches!(
            engine.check(&call_bash("cargo build", None)),
            Decision::Deny { message, .. } if message.contains("权限配置加载失败")
        ));
    }

    #[test]
    fn bypass_skips_all_asks_but_keeps_deny() {
        // ask 规则 + 危险命令 Confirm + 危险路径都该被 bypass 跳过；
        // 显式 deny 与工具 Forbid 仍然生效（bypass 只管不打扰）
        let mut rules = RuleSet::default();
        rules.add_runtime(RuleValue::tool("shell_exec"), Behavior::Ask);
        rules.add_runtime(
            RuleValue::with_content("shell_exec", "rm -rf:*"),
            Behavior::Deny,
        );
        let mut eng =
            PermissionEngine::from_parts(rules, Path::new("."), Vec::new(), true, Vec::new());

        // ask 规则命中 → 放行（非 bypass 下会是 Ask）
        assert!(matches!(
            eng.check(&call_bash("cargo build", None)),
            Decision::Allow { .. }
        ));
        // 危险命令 Confirm → 放行
        assert!(matches!(
            eng.check(&call_bash("git push origin main", confirm("git push:*"))),
            Decision::Allow { .. }
        ));
        // deny 仍然拒绝
        assert!(matches!(
            eng.check(&call_bash("rm -rf /tmp/x", None)),
            Decision::Deny { .. }
        ));
        // 工具 Forbid 仍然拒绝
        let forbid = Some(ToolVerdict::Forbid {
            reason: "禁止".into(),
        });
        assert!(matches!(
            eng.check(&call_bash("anything", forbid)),
            Decision::Deny { .. }
        ));
    }

    #[test]
    fn multi_path_rules_require_all_paths_for_allow() {
        let p1 = PathBuf::from("src/one.rs");
        let p2 = PathBuf::from("src/two.rs");
        let paths = vec![p1.clone(), p2.clone()];

        let mut rules = RuleSet::default();
        rules.add_runtime(
            RuleValue::with_content("read_file", p2.to_string_lossy()),
            Behavior::Deny,
        );
        let mut engine = PermissionEngine::with_rules(rules, false);
        assert!(matches!(
            engine.check(&call_read(&paths)),
            Decision::Deny { .. }
        ));

        let mut rules = RuleSet::default();
        rules.add_runtime(
            RuleValue::with_content("read_file", p1.to_string_lossy()),
            Behavior::Allow,
        );
        rules.add_runtime(
            RuleValue::with_content("read_file", p2.to_string_lossy()),
            Behavior::Ask,
        );
        let mut engine = PermissionEngine::with_rules(rules, false);
        assert!(matches!(
            engine.check(&call_read(&paths)),
            Decision::Ask { .. }
        ));

        let mut rules = RuleSet::default();
        for path in [&p1, &p2] {
            rules.add_runtime(
                RuleValue::with_content("read_file", path.to_string_lossy()),
                Behavior::Allow,
            );
        }
        let mut engine = PermissionEngine::with_rules(rules, false);
        assert!(matches!(
            engine.check(&call_read(&paths)),
            Decision::Allow { .. }
        ));
    }

    #[test]
    fn command_danger_is_assessed_by_permission_engine() {
        let mut eng = PermissionEngine::with_rules(RuleSet::default(), false);
        let decision = eng.check(&call_bash("git push --force origin main", None));
        let Decision::Ask { suggestions, .. } = decision else {
            panic!("危险命令应由引擎识别并询问: {decision:?}");
        };
        assert_eq!(suggestions.len(), 1);
    }

    /// 复合命令按段扫：危险命令藏在 && 后面照样询问，合法的复合命令放行
    #[test]
    fn compound_command_asks_when_any_segment_is_dangerous() {
        let mut eng = PermissionEngine::with_rules(RuleSet::default(), false);
        let Decision::Ask { message, .. } = eng.check(&call_bash("echo hi && rm -rf /", None))
        else {
            panic!("藏在 && 后面的 rm -rf 应询问");
        };
        assert!(message.contains("危险命令"), "{message}");
        assert!(matches!(
            eng.check(&call_bash("echo hi && echo ok", None)),
            Decision::Allow { .. }
        ));
    }

    #[test]
    fn provider_forbid_wins_over_command_confirm() {
        let mut eng = PermissionEngine::with_rules(RuleSet::default(), false);
        let provider_verdict = Some(ToolVerdict::Forbid {
            reason: "来源声明该操作禁止".into(),
        });
        let decision = eng.check(&call_bash("git push --force origin main", provider_verdict));
        assert!(matches!(decision, Decision::Deny { .. }));
    }

    #[test]
    fn provider_confirm_asks_for_tool_without_command_fact() {
        let mut eng = PermissionEngine::with_rules(RuleSet::default(), false);
        let facts = ToolFacts {
            name: "mcp__github__delete_issue",
            paths: &[],
            command: None,
            provider_verdict: confirm("issue:12"),
        };
        assert!(matches!(eng.check(&facts), Decision::Ask { .. }));
    }

    #[test]
    fn confirm_asks_then_allow_rule_exempts() {
        let mut eng = PermissionEngine::with_rules(RuleSet::default(), false);
        // 1. 无规则时 Confirm → Ask，且带落规则的 suggestion
        let d = eng.check(&call_bash("rm -rf build", confirm("rm -rf:*")));
        let Decision::Ask { suggestions, .. } = d else {
            panic!("Confirm 应询问, got: {d:?}");
        };
        assert_eq!(suggestions.len(), 1);

        // 2. 用户「以后都允许」落 allow 规则 → 同键 Confirm 不再问
        eng.apply_approval(&ApprovalDecision::AllowAlways {
            rule: RuleValue::with_content("shell_exec", "rm -rf:*"),
        });
        assert!(matches!(
            eng.check(&call_bash("rm -rf build", confirm("rm -rf:*"))),
            Decision::Allow { .. }
        ));
        // 3. 但不同键的 Confirm 仍问（豁免按豁免键，不按工具）
        assert!(matches!(
            eng.check(&call_bash("git push -f", confirm("git push --force:*"))),
            Decision::Ask { .. }
        ));
        // 4. allow 豁免不碰 deny（红线在链首）；ask 与危险路径则被运行时
        // allow 规则豁免定序（见下一个测试）
        eng.apply_rule_update(&RuleUpdate::AddRules {
            destination: RuleSource::Session,
            rules: vec![RuleValue::with_content("shell_exec", "rm -rf:*")],
            behavior: Behavior::Deny,
        });
        assert!(matches!(
            eng.check(&call_bash("rm -rf build", confirm("rm -rf:*"))),
            Decision::Deny { .. }
        ));
    }

    /// 定序：运行时 allow 规则压在 ask 规则与危险路径之前——
    /// 用户「以后都允许」一次，本作用域内同类调用不再弹窗；建议精确到
    /// 本次调用的目标（命令整条 / 命中路径）
    #[test]
    fn runtime_allow_exempts_ask_and_dangerous_path() {
        // ask 规则（文件夹层）命中且带建议
        let mut rules = RuleSet::from_loaded(vec![LoadedRule {
            source: RuleSource::Folder,
            behavior: Behavior::Ask,
            value: RuleValue::with_content("shell_exec", "git push:*"),
        }]);
        let mut eng = PermissionEngine::with_rules(rules.clone(), false);
        let d = eng.check(&call_bash("git push origin main", None));
        let Decision::Ask { suggestions, .. } = d else {
            panic!("ask 规则应询问: {d:?}");
        };
        assert_eq!(suggestions.len(), 1, "ask 规则 Ask 也带建议");

        // 落同目标的运行时 allow → 豁免不再问
        rules.add_runtime(
            RuleValue::with_content("shell_exec", "git push:*"),
            Behavior::Allow,
        );
        let mut eng = PermissionEngine::with_rules(rules, false);
        assert!(matches!(
            eng.check(&call_bash("git push origin main", None)),
            Decision::Allow { .. }
        ));

        // 危险路径：建议针对命中路径；allow 后同路径豁免、别处仍问
        let wem_json = PathBuf::from("wem.json");
        let mut eng2 = PermissionEngine::from_parts(
            RuleSet::default(),
            Path::new("."),
            Vec::new(),
            false,
            vec!["wem.json".into()],
        );
        let d = eng2.check(&call_read(std::slice::from_ref(&wem_json)));
        let Decision::Ask { suggestions, .. } = d else {
            panic!("危险路径应询问: {d:?}");
        };
        assert_eq!(suggestions.len(), 1);
        eng2.apply_approval(&ApprovalDecision::AllowAlways {
            rule: RuleValue::with_content("read_file", wem_json.to_string_lossy()),
        });
        assert!(matches!(
            eng2.check(&call_read(std::slice::from_ref(&wem_json))),
            Decision::Allow { .. }
        ));
        assert!(matches!(
            eng2.check(&call_read(&[PathBuf::from(".git/config")])),
            Decision::Ask { .. }
        ));
    }

    #[test]
    fn dangerous_path_asks() {
        let mut eng = PermissionEngine::from_parts(
            RuleSet::default(),
            Path::new("."),
            Vec::new(),
            false,
            vec!["wem.json".into()],
        );
        // wem.json 即使 bypass 也 Ask
        assert!(matches!(
            eng.check(&call_read(&[PathBuf::from("wem.json")])),
            Decision::Ask { .. }
        ));
        // .git/config 同理
        assert!(matches!(
            eng.check(&call_read(&[PathBuf::from(".git/config")])),
            Decision::Ask { .. }
        ));
        // 多路径：任何一条命中即问
        assert!(matches!(
            eng.check(&call_read(&[
                PathBuf::from("src/main.rs"),
                PathBuf::from(".wem/permissions.json")
            ])),
            Decision::Ask { .. }
        ));
    }

    #[test]
    fn unmatched_defaults_to_allow() {
        let mut eng = PermissionEngine::with_rules(RuleSet::default(), false);
        // Bypass：无规则匹配 → 直接 Allow（不弹确认）
        assert!(matches!(
            eng.check(&call_read(&[PathBuf::from("/tmp/proj/src/main.rs")])),
            Decision::Allow { .. }
        ));
    }

    #[test]
    fn ask_rule_intercepts() {
        let mut eng = PermissionEngine::with_rules(RuleSet::default(), false);
        assert!(matches!(
            eng.check(&call_bash("npm run dev", None)),
            Decision::Allow { .. }
        ));
        eng.apply_rule_update(&RuleUpdate::AddRules {
            destination: RuleSource::Session,
            rules: vec![RuleValue::with_content("shell_exec", "npm run:*")],
            behavior: Behavior::Ask,
        });
        assert!(matches!(
            eng.check(&call_bash("npm run dev", None)),
            Decision::Ask { .. }
        ));
    }
}
