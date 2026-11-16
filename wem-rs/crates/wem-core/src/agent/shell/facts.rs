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
        // 只验「stdin 也算命令事实」：危险命令识别应命中。裁决链路归
        // permission 引擎自己的测试，这里不越层，也不读家目录配置
        assert!(
            crate::agent::permission::danger::confirm_for(&command).is_some(),
            "stdin 里的命令应被危险命令识别器看到"
        );
    }
}
