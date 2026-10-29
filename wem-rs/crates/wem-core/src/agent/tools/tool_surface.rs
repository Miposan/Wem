//! 工具面裁剪——「这个 agent 能看到哪些工具」的唯一答案。
//!
//! 会话建立、子 agent 出生、配置变化都调 effective_tools，
//! 裁剪依据不再散在各调用点的 retain 里。

/// 裁剪时要考虑的角色
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRole {
    /// 主 agent：完整工具面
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
pub fn effective_tools(role: ToolRole, allowed: &[String], all: &[String]) -> Vec<String> {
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
}
