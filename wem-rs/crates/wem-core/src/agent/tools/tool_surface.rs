//! Agent 工具面——把进程级工具箱解析成某个 Agent 在当前 Step 可用的工具。

use std::collections::BTreeMap;

use crate::agent::provider::ToolDef;

use super::{ToolEntry, ToolRegistry};

/// 裁剪时要考虑的角色
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRole {
    /// 主 agent：按会话配置筛选
    Main,
    /// 子 agent：树状不生图是不变量——派发类工具一律剔除，
    /// 不受显式指定的工具列表影响
    SubAgent,
}

/// 子 agent 不能持有的工具：派发类（树状不生图的不变量，子 agent 再派
/// 子 agent 会失控）+ 用户交互类（ask_user 的挂起槽只在主 runtime，
/// 子 agent 卡住走 send_to_agent 问主 agent 的既有通道）
pub const SUB_AGENT_EXCLUDED_TOOLS: &[&str] = &["spawn_agent", "fork_current", "ask_user"];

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
    if role == ToolRole::SubAgent {
        v.retain(|name| !SUB_AGENT_EXCLUDED_TOOLS.contains(&name.as_str()));
    }
    v
}

/// 某个 Agent 在某个 Step 实际可用的工具快照。
///
/// `ToolRegistry` 是进程级工具箱，会随来源变化；`AgentToolSet` 在 Step
/// 组装开始时从工具箱解析一次，之后模型声明和工具执行都使用这份快照。
#[derive(Clone)]
pub struct AgentToolSet {
    entries: BTreeMap<String, ToolEntry>,
    defs: Vec<ToolDef>,
    generation: u64,
}

impl AgentToolSet {
    pub fn resolve(registry: &ToolRegistry, role: ToolRole, allowed: &[String]) -> Self {
        let names = effective_tools(role, allowed, &registry.all_names());
        let entries: BTreeMap<String, ToolEntry> = names
            .into_iter()
            .filter_map(|name| registry.get(&name).map(|entry| (name, entry)))
            .collect();
        let defs = entries.values().map(|entry| entry.def.clone()).collect();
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
            .map(|entry| {
                let tool = entry.tool();
                (tool.name(), tool.prompt())
            })
            .collect()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn empty_allowed_means_all() {
        let all = s(&["file_read", "shell_exec", "spawn_agent"]);
        assert_eq!(effective_tools(ToolRole::Main, &[], &all), all);
    }

    #[test]
    fn sub_agent_never_dispatches() {
        let all = s(&[
            "file_read",
            "spawn_agent",
            "fork_current",
            "ask_user",
            "shell_exec",
        ]);
        let got = effective_tools(ToolRole::SubAgent, &[], &all);
        assert_eq!(got, s(&["file_read", "shell_exec"]));
        // 显式指定也绕不过（树状不生图是不变量）
        let explicit = s(&["file_read", "spawn_agent"]);
        let got = effective_tools(ToolRole::SubAgent, &explicit, &all);
        assert_eq!(got, s(&["file_read"]));
    }

    #[test]
    fn unknown_names_silently_dropped() {
        let all = s(&["file_read", "shell_exec"]);
        let got = effective_tools(ToolRole::Main, &s(&["file_read", "nope"]), &all);
        assert_eq!(got, s(&["file_read"]));
    }

    #[test]
    fn agent_tool_set_is_a_snapshot() {
        let mut registry = ToolRegistry::new();
        let generation = registry.generation();
        let set = AgentToolSet::resolve(&registry, ToolRole::Main, &[]);
        assert_eq!(set.generation(), generation);
        assert!(set.contains("file_read"));
        assert!(!set.contains("spawn_agent"));

        registry.remove_origin(&crate::agent::tools::ToolOrigin::BuiltIn);
        assert!(!registry.all_names().iter().any(|name| name == "file_read"));
        assert!(set.contains("file_read"), "Step 快照不随工具箱变化");
    }
}
