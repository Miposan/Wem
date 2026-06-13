//! ShellOps — Shell 命令执行工具
//!
//! override `target_command`（供权限引擎做命令规则匹配）。
//! `is_write` 不 override（默认 false：acceptEdits 不自动批准 Bash，Bash 始终单独判定）。
//! `check_permissions`（命令分类 / 注入检测）为 P1 实现，当前 passthrough。

use async_trait::async_trait;
use serde::Deserialize;

use super::{Tool, ToolContext, ToolResult};

/// 从 args 提取 command 字段
fn extract_command(args: &serde_json::Value) -> Option<String> {
    args.get("command").and_then(|v| v.as_str()).map(String::from)
}

pub struct ShellExec;

#[derive(Deserialize)]
struct ShellExecArgs {
    command: String,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[async_trait]
impl Tool for ShellExec {
    fn name(&self) -> &str { "shell_exec" }
    fn description(&self) -> &str { "Execute a shell command and return output" }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command to execute" },
                "timeout_secs": { "type": "integer", "description": "Timeout in seconds (default 30)" }
            },
            "required": ["command"]
        })
    }
    fn prompt(&self) -> &str {
        "Execute a shell command and return output.\n\
         **When to use**: Running build tools, package managers, git commands, or other CLI utilities.\n\
         **Tips**:\n\
         - Working directory is the session's working dir.\n\
         - Default timeout is 30 seconds; use `timeout_secs` for long-running commands.\n\
         - Avoid interactive commands (they will hang until timeout).\n\
         - Use with caution — destructive commands (rm -rf, force push) should be confirmed."
    }

    fn target_command(&self, args: &serde_json::Value) -> Option<String> {
        extract_command(args)
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: ShellExecArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };

        let timeout = tokio::time::Duration::from_secs(args.timeout_secs.unwrap_or(30));

        let output = tokio::time::timeout(
            timeout,
            if cfg!(target_os = "windows") {
                tokio::process::Command::new("cmd")
                    .args(["/C", &args.command])
                    .current_dir(&ctx.working_dir)
                    .output()
            } else {
                tokio::process::Command::new("sh")
                    .arg("-c")
                    .arg(&args.command)
                    .current_dir(&ctx.working_dir)
                    .output()
            },
        )
        .await;

        match output {
            Ok(Ok(output)) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                if output.status.success() {
                    ToolResult::ok(stdout.to_string())
                } else {
                    ToolResult::error(format!(
                        "exit code {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                        output.status.code().unwrap_or(-1),
                        stdout,
                        stderr,
                    ))
                }
            }
            Ok(Err(e)) => ToolResult::error(format!("Failed to execute: {}", e)),
            Err(_) => ToolResult::error("Command timed out"),
        }
    }
}
