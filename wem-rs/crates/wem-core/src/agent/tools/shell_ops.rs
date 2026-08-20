//! ShellOps — Shell 命令执行工具
//!
//! category = Shell（default_read_only = false），故 is_read_only 用默认 false：
//! 所有 shell 命令按写操作对待，acceptEdits 不自动批准，始终单独判定。
//! override command_target（供权限引擎做命令规则匹配）。
//! check_permissions（命令分类 / 注入检测）为后续阶段实现，当前 passthrough。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolCategory, ToolContext, ToolResult, schema_for};

/// 从 args 提取 command 字段
fn extract_command(args: &serde_json::Value) -> Option<String> {
    args.get("command").and_then(|v| v.as_str()).map(String::from)
}

/// 超时后按 pid 终止进程树（防孤儿进程继续跑）
#[cfg(target_os = "windows")]
fn kill_process_tree(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .status();
}
#[cfg(not(target_os = "windows"))]
fn kill_process_tree(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status();
}

/// 前台命令超时上限（模型设 timeout_secs 也钳到这一档——无限时/超长超时会
/// 让一个卡死命令把整个 agent turn 锁死，用户只能靠 Ctrl+C 硬杀）
const MAX_TIMEOUT_SECS: u64 = 300;

pub struct ShellExec;

#[derive(Deserialize, JsonSchema)]
struct ShellExecArgs {
    /// Shell command to execute
    command: String,
    /// Timeout in seconds (default 30, capped at 300)
    #[serde(default)]
    timeout_secs: Option<u64>,
    /// Run in background and return immediately with a task id.
    /// A completion notice with output tail arrives when the command finishes.
    #[serde(default)]
    run_in_background: bool,
}

/// 构造跨平台 shell 命令（前台 shell_exec 与后台任务共用）。
/// Windows 默认 shell 用 PowerShell（现代 Windows 默认；cmd /C 的引号解析会破坏
/// $_.Name 等 PowerShell 语法——实测 cmd 包装后命令变成文本回显、$_ 丢失）。
/// 前置设置 UTF-8 输出编码，保证中文输出按 UTF-8 到管道（否则 GBK 乱码）。
pub(crate) fn build_shell_command(
    command: &str,
    working_dir: &std::path::Path,
) -> tokio::process::Command {
    let effective_command = if cfg!(target_os = "windows") {
        format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8; {}", command)
    } else {
        command.to_string()
    };
    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = tokio::process::Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", &effective_command]);
        c
    } else {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(&effective_command);
        c
    };
    cmd.current_dir(working_dir);
    cmd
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
         - Long builds/tests: set `run_in_background: true` to get a task id immediately;\n\
           a completion notice (with output tail) arrives when it finishes.\n\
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

        // 后台模式：spawn 后立即返回 task_id，完成时通知（输出经 background_task_list 查）
        if args.run_in_background {
            let task_id = ctx.background.spawn(
                args.command.clone(),
                ctx.chat_room_id.clone(),
                &ctx.working_dir,
                ctx.cancel.clone(),
            );
            return ToolResult::ok(format!(
                "Started background task {task_id}. Use background_task_list to check status and output."
            ));
        }

        // 超时钳制到上限：模型设超长 timeout_secs 不再合法（见 MAX_TIMEOUT_SECS）
        let timeout = tokio::time::Duration::from_secs(args.timeout_secs.unwrap_or(30).min(MAX_TIMEOUT_SECS));
        let mut cmd = build_shell_command(&args.command, &ctx.working_dir);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        // spawn + wait_with_output（而非 Command::output()）：超时/cancel 后按 pid 杀
        // 子进程，避免"只放弃等待、子进程成孤儿继续跑"的资源泄漏/脏状态问题。
        // select 三路：命令完成 / 用户 cancel（Ctrl+C）/ 超时——cancel 也必须能
        // 杀掉 shell（此前只等 timeout，用户中断后命令继续跑到超时才返回）。
        let output = match cmd.spawn() {
            Ok(child) => {
                let pid = child.id();
                tokio::select! {
                    r = child.wait_with_output() => match r {
                        Ok(o) => o,
                        Err(e) => return ToolResult::error(format!("Failed to wait: {}", e)),
                    },
                    _ = ctx.cancel.cancelled() => {
                        if let Some(pid) = pid {
                            kill_process_tree(pid);
                        }
                        return ToolResult::error("Command cancelled".to_string());
                    }
                    _ = tokio::time::sleep(timeout) => {
                        // 超时：按 pid 终止进程树（防孤儿，如卡住的 npm install 卡住）
                        if let Some(pid) = pid {
                            kill_process_tree(pid);
                        }
                        return ToolResult::error(format!(
                            "Command timed out after {}s (process killed)",
                            timeout.as_secs()
                        ));
                    }
                }
            }
            Err(e) => return ToolResult::error(format!("Failed to execute: {}", e)),
        };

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
}
