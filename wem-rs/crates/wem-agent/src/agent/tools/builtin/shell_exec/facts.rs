//! Shell facts — 提供给权限引擎的命令事实。

use super::args::{ShellInvocation, parse_invocation};

pub(crate) fn command_target(args: &serde_json::Value) -> Option<String> {
    let invocation = parse_invocation(args.clone()).ok()?;
    let ShellInvocation::Start { command, .. } = invocation;
    Some(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_target_is_the_command() {
        let target = command_target(&serde_json::json!({
            "command": "git push",
            "description": "push"
        }));
        assert_eq!(target.as_deref(), Some("git push"));
    }

    /// 危险命令必须作为命令事实交到权限引擎手上。裁决链路归 permission
    /// 引擎自己的测试，这里不越层，也不读家目录配置
    #[test]
    fn dangerous_command_reaches_the_permission_engine() {
        let args = serde_json::json!({
            "command": "git push --force origin main",
            "description": "force push"
        });
        let command = command_target(&args).expect("命令应作为命令事实");
        assert!(
            crate::agent::permission::danger::confirm_for(&command).is_some(),
            "危险命令应被危险命令识别器看到"
        );
    }
}
