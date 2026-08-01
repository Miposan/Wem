//! ShellOps — Shell 命令执行工具
//!
//! category = Shell（default_read_only = false），故 is_read_only 用默认 false：
//! 所有 shell 命令按写操作对待，acceptEdits 不自动批准，始终单独判定。
//! override `command_target`（供权限引擎做命令规则匹配）。
//! check_permissions（命令分类 / 注入检测）为后续阶段实现，当前 passthrough。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolCategory, ToolContext, ToolResult, schema_for};

/// 从 args 提取 command 字段
fn extract_command(args: &serde_json::Value) -> Option<String> {
    args.get("command").and_then(|v| v.as_str()).map(String::from)
}

pub struct ShellExec;

#[derive(Deserialize, JsonSchema)]
struct ShellExecArgs {
    /// Shell command to execute
    command: String,
    /// Timeout in seconds (default 30)
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[async_trait]
impl Tool for ShellExec {
    fn name(&self) -> &str { "shell_exec" }
    fn description(&self) -> &str { "Execute a shell command and return output" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<ShellExecArgs>() }
    fn prompt(&self) -> &str {
        "Execute a shell command and return output.\n\
         **When to use**: Build tools, package managers, git, or other CLI utilities.\n\
         **Tips**:\n\
         - Working directory is the session's working dir.\n\
         - Default shell: `sh` on Unix, **PowerShell on Windows** — write commands in the\n\
           corresponding syntax (e.g. on Windows use `$_.Name` in ForEach-Object).\n\
         - Default timeout 30s; use `timeout_secs` for long-running commands.\n\
         - Avoid interactive commands (they hang until timeout).\n\
         - Destructive commands (rm -rf, force push) require confirmation.\n\
         - For searching files by content use `grep`; by name use `glob` — more reliable than shelling out."
    }
    fn category(&self) -> ToolCategory { ToolCategory::Shell }
    // is_read_only 用分类默认 false（所有 shell 命令按写对待，单独判定）
    fn command_target(&self, args: &serde_json::Value) -> Option<String> { extract_command(args) }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: ShellExecArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };

        let timeout = tokio::time::Duration::from_secs(args.timeout_secs.unwrap_or(30));

        // Windows 默认 shell 用 PowerShell（现代 Windows 默认；cmd /C 的引号解析会破坏
        // `$_.Name` 等 PowerShell 语法——实测 cmd 包装后命令变成文本回显、`$_` 丢失）。
        // 前置设置 UTF-8 输出编码，保证中文输出按 UTF-8 到管道（否则 GBK 乱码）。
        let effective_command = if cfg!(target_os = "windows") {
            format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8; {}", args.command)
        } else {
            args.command.clone()
        };
        let output = tokio::time::timeout(
            timeout,
            if cfg!(target_os = "windows") {
                tokio::process::Command::new("powershell")
                    .args(["-NoProfile", "-NonInteractive", "-Command", &effective_command])
                    .current_dir(&ctx.working_dir)
                    .output()
            } else {
                tokio::process::Command::new("sh")
                    .arg("-c")
                    .arg(&effective_command)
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
