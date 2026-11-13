//! Agent 工具面——把进程级工具箱解析成某个 Agent 在当前 Step 可用的工具。

use std::collections::BTreeMap;
use std::collections::HashSet;

use crate::agent::provider::ToolDef;

use super::{AppRegistry, ToolEntry};

/// 裁剪时要考虑的角色
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRole {
    /// 主 agent：按会话配置筛选，并移除仅子 Agent 使用的工具
    Main,
    /// 子 agent：只能给主 agent 发消息，不能管理其他 Agent
    SubAgent,
}

/// 主 agent 不能持有的工具：子 Agent 向主 Agent 的单向通道。
pub const MAIN_AGENT_EXCLUDED_TOOLS: &[&str] = &["send_to_main"];

/// 子 agent 不能持有的工具：Agent 管理与用户交互只属于主 Agent；
/// 子 Agent 之间不能直接派活或通信。
pub const SUB_AGENT_EXCLUDED_TOOLS: &[&str] = &[
    "spawn_agent",
    "fork_current",
    "release_agent",
    "send_to_sub_agent",
    "ask_user",
];

/// 算出这个 agent 能看到的工具名集合。
///
/// 输入：角色、会话/agent 配置的显式列表（空 = 全部）、注册表的全部工具。
/// 输出：去重、按注册表顺序的工具名集合。
fn effective_tools(role: ToolRole, allowed: &[String], all: &[String]) -> Vec<String> {
    let mut v: Vec<String> = if allowed.is_empty() {
        all.to_vec()
    } else {
        // 显式列表里不在注册表中的名字静默剔除（拼写错误/已下架的工具）
        all.iter()
            .filter(|n| allowed.iter().any(|a| a == *n))
            .cloned()
            .collect()
    };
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
/// `AppRegistry` 是进程级工具箱，会随来源变化；`AgentToolSet` 在 Step
/// 组装开始时从工具箱解析一次，之后模型声明和工具执行都使用这份快照。
#[derive(Clone)]
pub struct AgentToolSet {
    entries: BTreeMap<String, ToolEntry>,
    defs: Vec<ToolDef>,
    generation: u64,
}

impl AgentToolSet {
    pub fn resolve(registry: &AppRegistry, role: ToolRole, allowed: &[String]) -> Self {
        let names = effective_tools(role, allowed, &registry.all_names());
        let entries: BTreeMap<String, ToolEntry> = names
            .into_iter()
            .filter_map(|name| registry.get(&name).map(|entry| (name, entry)))
            .collect();
        let defs = entries
            .values()
            .map(|entry| entry.spec.model_def())
            .collect();
        Self {
            entries,
            defs,
            generation: registry.generation(),
        }
    }

    pub fn get(&self, name: &str) -> Option<&ToolEntry> {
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

    pub fn app_ids(&self) -> HashSet<String> {
        self.entries
            .values()
            .filter_map(|entry| entry.app_id.as_ref().map(|id| id.as_str().to_string()))
            .collect()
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
        let all = s(&["file_read", "shell_exec", "spawn_agent"]);
        assert_eq!(effective_tools(ToolRole::Main, &[], &all), all);
    }

    #[test]
    fn role_specific_agent_tools_do_not_leak() {
        let all = s(&[
            "file_read",
            "spawn_agent",
            "fork_current",
            "release_agent",
            "send_to_sub_agent",
            "send_to_main",
            "ask_user",
            "shell_exec",
        ]);
        let got = effective_tools(ToolRole::SubAgent, &[], &all);
        assert_eq!(got, s(&["file_read", "send_to_main", "shell_exec"]));
        let explicit = s(&["file_read", "spawn_agent", "send_to_sub_agent"]);
        let got = effective_tools(ToolRole::SubAgent, &explicit, &all);
        assert_eq!(got, s(&["file_read"]));

        let got = effective_tools(ToolRole::Main, &[], &all);
        assert!(!got.contains(&"send_to_main".to_string()));
        assert!(got.contains(&"send_to_sub_agent".to_string()));
    }

    #[test]
    fn unknown_names_silently_dropped() {
        let all = s(&["file_read", "shell_exec"]);
        let got = effective_tools(ToolRole::Main, &s(&["file_read", "nope"]), &all);
        assert_eq!(got, s(&["file_read"]));
    }

    #[test]
    fn agent_tool_set_is_a_snapshot() {
        let registry = AppRegistry::new();
        let generation = registry.generation();
        let set = AgentToolSet::resolve(&registry, ToolRole::Main, &[]);
        assert_eq!(set.generation(), generation);
        assert!(set.contains("file_read"));
        assert!(!set.contains("spawn_agent"));

        registry.remove_origin(&crate::agent::tools::ToolOrigin::BuiltIn);
        assert!(!registry.all_names().iter().any(|name| name == "file_read"));
        assert!(set.contains("file_read"), "Step 快照不随工具箱变化");
    }

    #[test]
    fn next_resolution_sees_runtime_tool_changes() {
        let registry = AppRegistry::new();
        let first = AgentToolSet::resolve(&registry, ToolRole::Main, &[]);
        assert!(!first.contains("live_probe"));

        registry.register_runtime(Arc::new(LiveProbe));
        let next = AgentToolSet::resolve(&registry, ToolRole::Main, &[]);
        assert!(next.contains("live_probe"));
    }
}
