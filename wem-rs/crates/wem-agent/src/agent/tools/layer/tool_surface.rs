//! Agent 工具面——把进程级工具箱解析成某个 Agent 在当前 Step 可用的工具。

use std::collections::HashSet;
use std::collections::{BTreeMap, BTreeSet};

use crate::agent::estimate::estimate_tool;
use crate::agent::source_id::SourceId;
use wem_provider::ToolDef;

use super::registry::{ToolEntry, ToolRegistry};

/// 裁剪时要考虑的角色
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRole {
    /// 主 agent：按会话配置筛选，并移除仅子 Agent 使用的工具
    Main,
    /// 子 agent：只能给主 agent 发消息，不能管理其他 Agent
    SubAgent,
}

/// 主 agent 不能持有的工具：子 Agent 向主 Agent 的单向通道。
pub(crate) const MAIN_AGENT_EXCLUDED_TOOLS: &[&str] = &["send_to_main"];

/// agent 之间的协议通道与池位管理：运行时结构，不是可选能力。
/// 白名单可以裁掉工具能力，但不能裁掉回传通道——子 agent 若拿不到
/// send_to_main，就跑完也交不回结果（实拍：它调用时得到「工具不存在」，
/// 结果只能塞在消息体里）；运行时那边还在按「你必须调 send_to_main」提醒。
/// 角色差异由下面的 excluded 列表管，白名单不管
const PROTOCOL_TOOLS: &[&str] = &[
    "spawn_agent",
    "agent_list",
    "send_to_sub_agent",
    "send_to_main",
    "fork_current",
    "release_agent",
];

/// 子 agent 不能持有的工具：Agent 管理与用户交互只属于主 Agent；
/// 子 Agent 之间不能直接派活或通信。
pub(crate) const SUB_AGENT_EXCLUDED_TOOLS: &[&str] = &[
    "spawn_agent",
    "agent_list",
    "fork_current",
    "release_agent",
    "send_to_sub_agent",
    "ask_user",
];

/// 核心来源 = 内置来源：coding agent 的基础能力，直接进模型声明面，
/// 不需要 source_set_enabled。
///
/// 判据只有前缀一处。来源名的家是注册处的 SourceId::builtin("filesystem")——
/// 这里曾另存一份 "builtin:xxx" 清单，是同一批名字的第三份拷贝（注册处、
/// 清单、前缀拼接各一份）：注册处改名而忘改清单，那个来源的工具就静默从模型
/// 声明面消失，要 source_set_enabled 才回来。今天 8 个内置来源恰好全在核心
/// 集合里，两种判法本来就等价。将来真有「内置但可选」的来源，那时再加一个显式
/// 标记，且只加在有需要的那一处
pub fn is_core_source(source: &str) -> bool {
    source.starts_with(SourceId::BUILTIN_PREFIX)
}

/// 算出这个 agent 能看到的工具名集合。
///
/// 输入：角色、会话/agent 配置的显式列表（空 = 全部）、注册表的全部工具。
/// 输出：去重、按注册表顺序的工具名集合。
///
/// 白名单只对子 agent 起裁剪作用（父级给它哪几样，它就只该有哪几样）。
/// 主 agent 一律跟着注册表走：内核新增、删除、改名工具，下一步自动生效——
/// 此前主 agent 也按白名单裁剪，而白名单是创建会话时物化的「当时的全部工具」
/// 快照，结果后加的内置工具（history_search / timer / source_list …）对老会话
/// 永远不可见。显式列表里不在注册表中的名字照旧静默剔除（拼写错误 / 已下架）
/// allowed 进来之前已由调用方按注册表的别名表归一成规范名
fn effective_tools(role: ToolRole, allowed: &[String], all: &[String]) -> Vec<String> {
    let mut v: Vec<String> = match role {
        ToolRole::Main => all.to_vec(),
        ToolRole::SubAgent if allowed.is_empty() => all.to_vec(),
        ToolRole::SubAgent => all
            .iter()
            .filter(|n| allowed.iter().any(|a| a == *n))
            .cloned()
            .collect(),
    };
    // 协议通道始终在（前提是注册表里有），再按角色去掉不该有的
    for name in PROTOCOL_TOOLS {
        if all.iter().any(|registered| registered == name)
            && !v.iter().any(|present| present == name)
        {
            v.push((*name).to_string());
        }
    }
    let excluded = match role {
        ToolRole::Main => MAIN_AGENT_EXCLUDED_TOOLS,
        ToolRole::SubAgent => SUB_AGENT_EXCLUDED_TOOLS,
    };
    if !excluded.is_empty() {
        v.retain(|name| !excluded.contains(&name.as_str()));
    }
    v
}

/// 某个 Agent 在某个 Step 实际可用的工具快照。
///
/// ToolRegistry 是进程级工具箱，会随来源变化；AgentToolSet 在 Step
/// 组装开始时从工具箱解析一次，之后模型声明和工具执行都使用这份快照。
#[derive(Clone)]
pub struct AgentToolSet {
    entries: BTreeMap<String, ToolEntry>,
    defs: Vec<ToolDef>,
    generation: u64,
    discoverable_sources: BTreeSet<String>,
    deferred_sources: Vec<String>,
    /// 注册表别名表的快照：模型写的名字按它归一到本快照里的规范名
    aliases: BTreeMap<String, String>,
}

impl AgentToolSet {
    pub fn resolve(
        registry: &ToolRegistry,
        role: ToolRole,
        allowed: &[String],
        enabled_sources: &[String],
        schema_budget: u32,
    ) -> Self {
        // 白名单归一一次，后面「裁剪」和「可选来源点名」都用同一份规范名
        let all = registry.all_names();
        let allowed = registry.canonicalize_names(allowed);
        let names = effective_tools(role, &allowed, &all);
        let candidates: BTreeMap<String, ToolEntry> = names
            .into_iter()
            .filter_map(|name| registry.get(&name).map(|entry| (name, entry)))
            .collect();

        let mut discoverable_sources = BTreeSet::new();
        let mut selected: BTreeMap<String, ToolEntry> = BTreeMap::new();
        let mut optional_sources: BTreeMap<String, Vec<&ToolEntry>> = BTreeMap::new();
        for (name, entry) in &candidates {
            let Some(source) = entry.source.as_ref() else {
                selected.insert(name.clone(), entry.clone());
                continue;
            };
            let source_key = source.as_str().to_string();
            discoverable_sources.insert(source_key.clone());
            // 可选来源只有被「点名启用」才进候选：enabled_sources 里点了这个来源，
            // 或者白名单里点了它的某个 operation。此前写的是「白名单非空就全部
            // 候选」——那是把「点名」当成了「开了开关」，谁的白名单里有个别的
            // 工具，所有可选来源都会被拉进声明面
            let named = allowed.iter().any(|a| a == name);
            if is_core_source(&source_key)
                || named
                || enabled_sources.iter().any(|enabled| enabled == &source_key)
            {
                if is_core_source(&source_key) {
                    selected.insert(name.clone(), entry.clone());
                } else {
                    optional_sources.entry(source_key).or_default().push(entry);
                }
            }
        }
        // 没装成的来源没有工具条目，但目录查询要能问到它为什么不可用：
        // 可发现 = 有工具条目，或安装方交代过它没装成
        discoverable_sources.extend(
            registry
                .source_failures()
                .into_keys()
                .map(|source| source.as_str().to_string()),
        );

        let mut used_tokens = selected
            .values()
            .map(|entry| estimate_tool(&entry.spec.model_def()))
            .sum::<u32>();
        let mut deferred_sources = Vec::new();
        for (source, entries) in optional_sources {
            let source_tokens: u32 = entries
                .iter()
                .map(|entry| estimate_tool(&entry.spec.model_def()))
                .sum();
            let fits = schema_budget == 0 || used_tokens + source_tokens <= schema_budget;
            if fits {
                used_tokens += source_tokens;
                selected.extend(
                    entries
                        .into_iter()
                        .map(|entry| (entry.spec.name.clone(), entry.clone())),
                );
            } else {
                deferred_sources.push(source);
            }
        }
        let defs = selected
            .values()
            .map(|entry| entry.spec.model_def())
            .collect();

        Self {
            entries: selected,
            defs,
            generation: registry.generation(),
            discoverable_sources,
            deferred_sources,
            aliases: registry.aliases(),
        }
    }

    /// 模型写的工具名 → 本快照里的规范名。先认拼写差异，再查别名；目标不在本
    /// 快照里就不映射，走「未知工具」。命中别名时带一句说明，执行后回灌给模型
    pub(crate) fn resolve_name(&self, name: &str) -> Option<(String, Option<String>)> {
        let available: Vec<String> = self.defs.iter().map(|def| def.name.clone()).collect();
        super::args::resolve_tool_name(name, &available, &self.aliases)
    }

    pub(crate) fn get(&self, name: &str) -> Option<&ToolEntry> {
        self.entries.get(name)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    pub fn defs(&self) -> &[ToolDef] {
        &self.defs
    }

    pub fn prompts(&self) -> Vec<(&str, &str)> {
        self.entries
            .values()
            .map(|entry| (entry.spec.name.as_str(), entry.spec.usage.as_str()))
            .collect()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn source_ids(&self) -> HashSet<String> {
        self.entries
            .values()
            .filter_map(|entry| entry.source.as_ref().map(|id| id.as_str().to_string()))
            .collect()
    }

    pub fn discoverable_source_ids(&self) -> HashSet<String> {
        self.discoverable_sources.iter().cloned().collect()
    }

    pub fn deferred_source_ids(&self) -> &[String] {
        &self.deferred_sources
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::agent::tools::{Tool, ToolContext, ToolResult};

    struct LiveProbe;

    #[async_trait::async_trait]
    impl Tool for LiveProbe {
        fn name(&self) -> &str {
            "live_probe"
        }

        fn description(&self) -> &str {
            "live probe"
        }

        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({})
        }

        fn summary(&self, _: &serde_json::Value, _: &ToolResult) -> String {
            "probe".into()
        }

        async fn execute(&self, _: serde_json::Value, _: &ToolContext) -> ToolResult {
            ToolResult::ok("ok")
        }
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn empty_allowed_means_all() {
        let all = s(&["read_file", "shell_exec", "spawn_agent"]);
        assert_eq!(effective_tools(ToolRole::Main, &[], &all), all);
    }

    #[test]
    fn role_specific_agent_tools_do_not_leak() {
        let all = s(&[
            "read_file",
            "spawn_agent",
            "fork_current",
            "release_agent",
            "send_to_sub_agent",
            "send_to_main",
            "ask_user",
            "shell_exec",
        ]);
        let got = effective_tools(ToolRole::SubAgent, &[], &all);
        assert_eq!(got, s(&["read_file", "send_to_main", "shell_exec"]));
        // 白名单能裁掉能力工具（spawn_agent / send_to_sub_agent），裁不掉回传
        // 通道：没有 send_to_main，子 agent 跑完也交不回结果
        let explicit = s(&["read_file", "spawn_agent", "send_to_sub_agent"]);
        let got = effective_tools(ToolRole::SubAgent, &explicit, &all);
        assert_eq!(got, s(&["read_file", "send_to_main"]));

        let got = effective_tools(ToolRole::Main, &[], &all);
        assert!(!got.contains(&"send_to_main".to_string()));
        assert!(got.contains(&"send_to_sub_agent".to_string()));
    }

    /// 白名单里的陌生名字静默剔除（拼写错误 / 已下架）——这条只在子 agent 上
    /// 生效，因为只有子 agent 的白名单起裁剪作用
    #[test]
    fn unknown_names_silently_dropped_for_sub_agent() {
        let all = s(&["read_file", "shell_exec"]);
        let got = effective_tools(ToolRole::SubAgent, &s(&["read_file", "nope"]), &all);
        assert_eq!(got, s(&["read_file"]));
    }

    /// 白名单里存的是改名前的旧写法（会话配置持久化了当时的工具集快照）：
    /// 求交前必须先归一到注册表规范名，否则子 agent 丢掉改名过的那批工具。
    /// 实测根因：八个子 agent 里五个报告「没有 read_file」——spawn 继承到的
    /// 白名单里写的是 file_read，交集后只剩名字没动过的工具
    #[test]
    fn stale_allowlist_names_are_canonicalized_for_sub_agent() {
        let registry = ToolRegistry::new();
        let all = s(&["read_file", "write_file", "shell_exec", "send_to_main"]);
        // 归一在 AgentToolSet::resolve 里按注册表的别名表做（file_read 是 read_file 声明的别名）
        let stale = registry.canonicalize_names(&s(&["file_read", "file_write", "shell_exec"]));
        let got = effective_tools(ToolRole::SubAgent, &stale, &all);
        assert_eq!(
            got,
            s(&["read_file", "write_file", "shell_exec", "send_to_main"]),
            "旧名要先归一成规范名再求交"
        );
    }

    /// 主 agent 的工具面跟着注册表走：配置里那份白名单即使写着别的名字，
    /// 也不能挡住注册表里的工具。回归实拍：老会话的白名单是创建时物化的
    /// 「当时的全部工具」，于是后加的内置工具（history_search 等）永远不可见
    #[test]
    fn main_agent_ignores_stale_allowlist() {
        let all = s(&["read_file", "history_search", "timer"]);
        let stale = s(&["read_file", "document_read", "send_to_agent"]);
        assert_eq!(effective_tools(ToolRole::Main, &stale, &all), all);
    }

    /// 协议通道不受白名单裁剪：子 agent 的白名单即使是从父级复制来的旧名单，
    /// 也必须能拿到 send_to_main（否则跑完交不回结果）；角色限制照旧生效
    #[test]
    fn sub_agent_keeps_protocol_tools_under_allowlist() {
        let all = s(&[
            "read_file",
            "spawn_agent",
            "send_to_main",
            "send_to_sub_agent",
        ]);
        let stale = s(&["read_file"]);
        let got = effective_tools(ToolRole::SubAgent, &stale, &all);
        assert!(got.contains(&"send_to_main".to_string()), "{got:?}");
        assert!(got.contains(&"read_file".to_string()), "{got:?}");
        assert!(
            !got.contains(&"spawn_agent".to_string()),
            "子 agent 不能再派子 agent: {got:?}"
        );
    }

    #[test]
    fn agent_tool_set_is_a_snapshot() {
        let registry = ToolRegistry::new();
        let generation = registry.generation();
        let set = AgentToolSet::resolve(&registry, ToolRole::Main, &[], &[], 0);
        assert_eq!(set.generation(), generation);
        assert!(set.contains("read_file"));
        assert!(!set.contains("spawn_agent"));

        registry.remove_origin(&crate::agent::tools::ToolOrigin::BuiltIn);
        assert!(!registry.all_names().iter().any(|name| name == "read_file"));
        assert!(set.contains("read_file"), "Step 快照不随工具箱变化");
    }

    #[test]
    fn next_resolution_sees_runtime_tool_changes() {
        let registry = ToolRegistry::new();
        let first = AgentToolSet::resolve(&registry, ToolRole::Main, &[], &[], 0);
        assert!(!first.contains("live_probe"));

        registry.register_runtime(Arc::new(LiveProbe));
        let next = AgentToolSet::resolve(&registry, ToolRole::Main, &[], &[], 0);
        assert!(next.contains("live_probe"));
    }

    #[test]
    fn optional_sources_are_discoverable_but_not_declared_by_default() {
        let registry = ToolRegistry::new();
        crate::tests::install_optional_source(&registry, "demo", "mcp__demo__probe");
        let set = AgentToolSet::resolve(
            &registry,
            ToolRole::Main,
            &[],
            &[],
            crate::agent::context::ContextPolicy::default().tool_schema_budget,
        );

        assert!(set.contains("read_file"));
        assert!(set.contains("source_list"));
        assert!(!set.contains("mcp__demo__probe"));
        assert!(set.discoverable_source_ids().contains("mcp:demo"));
    }

    #[test]
    fn enabled_sources_and_explicit_operations_are_declared() {
        let registry = ToolRegistry::new();
        crate::tests::install_optional_source(&registry, "demo", "mcp__demo__probe");
        let enabled = AgentToolSet::resolve(&registry, ToolRole::Main, &[], &s(&["mcp:demo"]), 0);
        assert!(enabled.contains("mcp__demo__probe"));

        let explicit =
            AgentToolSet::resolve(&registry, ToolRole::Main, &s(&["mcp__demo__probe"]), &[], 0);
        assert!(explicit.contains("mcp__demo__probe"));
    }

    #[test]
    fn optional_sources_are_deferred_when_schema_budget_is_exceeded() {
        let registry = ToolRegistry::new();
        crate::tests::install_optional_source(&registry, "demo", "mcp__demo__probe");
        let set = AgentToolSet::resolve(&registry, ToolRole::Main, &[], &s(&["mcp:demo"]), 1);

        assert!(set.contains("read_file"), "核心工具不受可选来源预算影响");
        assert!(!set.contains("mcp__demo__probe"));
        assert_eq!(set.deferred_source_ids(), &["mcp:demo".to_string()]);
    }
}
