//! Agent 工具面——把进程级工具箱解析成某个 Agent 在当前 Step 可用的工具。
//!
//! 哪些工具给哪个 agent 是业务决定（主 / 子、profile 差异），由 ToolSurface
//! 的实现给出名单；这里只按名单吸附，内核不认识任何具体工具名。

use std::collections::HashSet;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::agent::AgentKind;
use crate::agent::context::estimate_tool;
use crate::agent::tool_source::ToolSource;
use crate::provider::ToolDef;

use super::registry::{ToolEntry, ToolRegistry};

/// 某个 Agent 在某一步的工具名单（业务装配：哪些工具给谁）。
///
/// 每步都要重算，不能在装配时算一次就存下来：声明面要随运行时注册表变化
/// （MCP 来源在线安装/卸载、来源启用开关，都只在下一次 resolve 生效——见
/// next_resolution_sees_runtime_tool_changes）。允许名单（会话配置 / 派发方
/// 的 tools 参数）由实现决定怎么用：主 agent 可以忽略，子 agent 只能在清单
/// 内再收窄。
pub trait ToolSurface: Send + Sync {
    fn names(&self, kind: AgentKind, allowed: &[String], registry: &ToolRegistry) -> Vec<String>;
}

/// 核心来源 = 内置来源：coding agent 的基础能力，直接进模型声明面，
/// 不需要 source_set_enabled。
///
/// 判据只有前缀一处。来源名的家是注册处的 ToolSource::builtin("filesystem")——
/// 这里曾另存一份 "builtin:xxx" 清单，是同一批名字的第三份拷贝（注册处、
/// 清单、前缀拼接各一份）：注册处改名而忘改清单，那个来源的工具就静默从模型
/// 声明面消失，要 source_set_enabled 才回来。今天 8 个内置来源恰好全在核心
/// 集合里，两种判法本来就等价。将来真有「内置但可选」的来源，那时再加一个显式
/// 标记，且只加在有需要的那一处
pub fn is_core_source(source: &str) -> bool {
    source.starts_with(ToolSource::BUILTIN_PREFIX)
}

/// 某个 Agent 在某个 Step 实际可用的工具快照。
///
/// ToolRegistry 是进程级工具箱，会随来源变化；AgentToolSet 在 Step
/// 组装开始时从工具箱解析一次，之后模型声明和工具执行都使用这份快照。
#[derive(Clone)]
pub struct AgentToolSet {
    /// 唯一真相：名字 → 条目（快照里实际可用的工具）
    entries: BTreeMap<String, ToolEntry>,
    /// 声明面的派生快照：resolve 时从 entries 生成一次，clone 时共享。
    /// 不另存一份「可独立更新」的列表——名字集合一律从 entries 取
    defs: Arc<[ToolDef]>,
    generation: u64,
    discoverable_sources: BTreeSet<String>,
    deferred_sources: Vec<String>,
    /// 注册表别名表的快照：模型写的名字按它归一到本快照里的规范名
    aliases: BTreeMap<String, String>,
}

impl AgentToolSet {
    pub fn resolve(
        registry: &ToolRegistry,
        names: &[String],
        named: &[String],
        enabled_sources: &[String],
        schema_budget: u32,
    ) -> Self {
        // 两份名单都按注册表别名归一到规范名：旧写法（file_read 之类）要能命中
        let named = registry.canonicalize_names(named);
        let candidates: BTreeMap<String, ToolEntry> = registry
            .canonicalize_names(names)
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
            // 或者白名单里点了它的某个 operation。「白名单非空就全部候选」是把
            // 「点名」当成了「开了开关」：谁的白名单里有个别的工具，所有可选
            // 来源都会被拉进声明面
            let is_named = named.iter().any(|a| a == name);
            if is_core_source(&source_key)
                || is_named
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
        let defs: Arc<[ToolDef]> = selected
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
        let available: Vec<String> = self.entries.keys().cloned().collect();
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

    /// 名单即权威：空名单 = 空集（「空 = 全部」是旧的角色语义，已搬到业务侧）
    #[test]
    fn empty_names_resolve_to_an_empty_set() {
        let registry = crate::tests::probe_registry();
        let set = AgentToolSet::resolve(&registry, &[], &[], &[], 0);
        assert!(set.defs().is_empty());
    }

    /// 名单即权威：只吸附名单里存在的名字，输出按注册表顺序
    #[test]
    fn names_are_the_authority() {
        let registry = crate::tests::probe_registry();
        let set = AgentToolSet::resolve(&registry, &s(&["read_file", "grep"]), &[], &[], 0);
        let names: Vec<&str> = set.defs().iter().map(|def| def.name.as_str()).collect();
        assert_eq!(names, vec!["grep", "read_file"]);
    }

    /// 名单里的陌生名字静默剔除（拼写错误 / 已下架）
    #[test]
    fn unknown_names_are_silently_dropped() {
        let registry = crate::tests::probe_registry();
        let set = AgentToolSet::resolve(&registry, &s(&["read_file", "nope"]), &[], &[], 0);
        assert!(set.contains("read_file"));
        assert!(!set.contains("nope"));
    }

    /// 名单里存的是改名前的旧写法（会话配置持久化了当时的工具集快照）：
    /// 吸附前必须先归一到注册表规范名。实测根因：八个子 agent 里五个报告
    /// 「没有 read_file」——spawn 继承到的名单里写的是 file_read
    #[test]
    fn stale_names_are_canonicalized_before_matching() {
        let registry = crate::tests::probe_registry();
        let set = AgentToolSet::resolve(&registry, &s(&["read"]), &[], &[], 0);
        assert!(set.contains("read_file"), "别名要归一成规范名");
    }

    /// 点名只决定可选来源是否进声明面，不放宽名单：名单里没有的工具，
    /// 点名也拉不进来
    #[test]
    fn named_operations_only_choose_among_the_given_names() {
        let registry = crate::tests::probe_registry();
        crate::tests::install_optional_source(&registry, "demo", "mcp__demo__probe");
        let set = AgentToolSet::resolve(
            &registry,
            &s(&["read_file"]),
            &s(&["mcp__demo__probe"]),
            &[],
            0,
        );
        assert!(!set.contains("mcp__demo__probe"));

        let set = AgentToolSet::resolve(
            &registry,
            &s(&["read_file", "mcp__demo__probe"]),
            &s(&["mcp__demo__probe"]),
            &[],
            0,
        );
        assert!(set.contains("mcp__demo__probe"));
    }

    /// 可选来源默认只可发现、不声明：名单给了它（比如名单是注册表全量）也一样
    #[test]
    fn unnamed_optional_sources_stay_discoverable_only() {
        let registry = crate::tests::probe_registry();
        crate::tests::install_optional_source(&registry, "demo", "mcp__demo__probe");
        let set = AgentToolSet::resolve(&registry, &registry.all_names(), &[], &[], 0);
        assert!(!set.contains("mcp__demo__probe"));
        assert!(set.discoverable_source_ids().contains("mcp:demo"));
    }

    #[test]
    fn agent_tool_set_is_a_snapshot() {
        let registry = crate::tests::probe_registry();
        let generation = registry.generation();
        let set = AgentToolSet::resolve(&registry, &registry.all_names(), &[], &[], 0);
        assert_eq!(set.generation(), generation);
        assert!(set.contains("read_file"));

        registry.remove_origin(&crate::agent::tools::ToolOrigin::BuiltIn);
        assert!(!registry.all_names().iter().any(|name| name == "read_file"));
        assert!(set.contains("read_file"), "Step 快照不随工具箱变化");
    }

    #[test]
    fn next_resolution_sees_runtime_tool_changes() {
        let registry = ToolRegistry::new();
        let first = AgentToolSet::resolve(&registry, &registry.all_names(), &[], &[], 0);
        assert!(!first.contains("live_probe"));

        registry.register_runtime(Arc::new(LiveProbe));
        let next = AgentToolSet::resolve(&registry, &registry.all_names(), &[], &[], 0);
        assert!(next.contains("live_probe"));
    }

    #[test]
    fn enabled_sources_and_explicit_operations_are_declared() {
        let registry = crate::tests::probe_registry();
        crate::tests::install_optional_source(&registry, "demo", "mcp__demo__probe");
        let enabled =
            AgentToolSet::resolve(&registry, &registry.all_names(), &[], &s(&["mcp:demo"]), 0);
        assert!(enabled.contains("mcp__demo__probe"));

        let explicit = AgentToolSet::resolve(
            &registry,
            &registry.all_names(),
            &s(&["mcp__demo__probe"]),
            &[],
            0,
        );
        assert!(explicit.contains("mcp__demo__probe"));
    }

    #[test]
    fn optional_sources_are_deferred_when_schema_budget_is_exceeded() {
        let registry = crate::tests::probe_registry();
        crate::tests::install_optional_source(&registry, "demo", "mcp__demo__probe");
        let set =
            AgentToolSet::resolve(&registry, &registry.all_names(), &[], &s(&["mcp:demo"]), 1);

        assert!(set.contains("read_file"), "核心工具不受可选来源预算影响");
        assert!(!set.contains("mcp__demo__probe"));
        assert_eq!(set.deferred_source_ids(), &["mcp:demo".to_string()]);
    }
}
