//! Shell facts — 提供给权限引擎的命令事实。

use super::ShellInvocation;

pub(crate) fn command_target(args: &serde_json::Value) -> Option<String> {
    let invocation = super::parse_invocation(args.clone()).ok()?;
    match invocation {
        ShellInvocation::Start { command, .. } => Some(command),
        ShellInvocation::Continue { stdin, .. } => stdin.filter(|input| !input.trim().is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::permission::{PermissionEngine, ToolFacts};

    #[test]
    fn permission_target_covers_start_and_nonempty_stdin() {
        let start = command_target(&serde_json::json!({
            "command": "git push",
            "description": "push"
        }));
        assert_eq!(start.as_deref(), Some("git push"));

        let continuation = command_target(&serde_json::json!({
            "process_id": 3,
            "stdin": "git push\n"
        }));
        assert_eq!(continuation.as_deref(), Some("git push\n"));

        let poll = command_target(&serde_json::json!({"process_id": 3}));
        assert_eq!(poll, None);
    }

    #[test]
    fn nonempty_stdin_reaches_the_permission_engine() {
        let args = serde_json::json!({
            "process_id": 3,
            "stdin": "git push --force origin main\n"
        });
        let command = command_target(&args).expect("stdin 应作为命令事实");
        let facts = ToolFacts {
            name: "shell_exec",
            paths: &[],
            command: Some(&command),
            provider_verdict: None,
        };

        // 用显式空规则构造，不读家目录/项目配置——测试不能依赖环境里
        // 碰巧存在的 permissions.json（例如全局开了 bypass 的用户）
        assert!(matches!(
            PermissionEngine::with_config(crate::agent::permission::RuleSet::default()).check(&facts),
            wem_protocol::permission::Decision::Ask { .. }
        ));
    }
}
