//! ExecOps — 持久进程工具（exec_command / write_stdin）
//!
//! 对齐 Codex unified_exec：进程用 PTY 起、跨工具调用存活，process_id 接管。
//! - exec_command：起新进程或接管已有进程，yield 收集输出（非杀进程超时）；
//!   走 register_shell，verdict 与 shell_exec 共用危险识别器
//! - write_stdin：向运行中的进程写输入（交互）/ 轮询新输出；一般工具
//!   （命令判定已在起新进程时做过，接管/写输入不再判定）

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{ShellTool, Tool, ToolContext, ToolResult, schema_for, parse_tool_args};

/// 从 args 提取 command 字段（权限检查在 execute 前，避免完整反序列化）
fn extract_command(args: &serde_json::Value) -> Option<String> {
    args.get("command").and_then(|v| v.as_str()).map(String::from)
}

// ─── ExecCommand ──────────────────────────────────────────────

pub struct ExecCommand;

#[derive(Deserialize, JsonSchema)]
struct ExecCommandArgs {
    /// Shell command to execute
    command: String,
    /// Working directory (relative to session working dir, or absolute). Default: session working dir
    #[serde(default)]
    workdir: Option<String>,
    /// Wait up to this many ms for output (default 10000). If the process is still running,
    /// it keeps running in the background — use the returned process_id to continue later.
    #[serde(default)]
    yield_time_ms: Option<u64>,
    /// Continue an existing process by id (returns output since the last call).
    /// Omit to start a new process.
    #[serde(default)]
    process_id: Option<u64>,
}

#[async_trait]
impl Tool for ExecCommand {
    fn name(&self) -> &str { "exec_command" }
    fn description(&self) -> &str {
        "Run a command in a persistent terminal session (PTY). Process survives across calls via process_id."
    }
    fn input_schema(&self) -> serde_json::Value { schema_for::<ExecCommandArgs>() }
    fn prompt(&self) -> &str {
        "Run a command in a persistent session (Unix PTY / Windows pipeline).\n\
         **When to use**: Commands that need a long-running process, or interactive tools.\n\
         **Key behavior**:\n\
         - Default shell: `sh` on Unix, **PowerShell on Windows** — write commands in the\n\
           corresponding syntax (e.g. on Windows use `$_.Name` in ForEach-Object).\n\
         - `yield_time_ms` is NOT a timeout — it waits up to that long for output. If the command is still\n\
           running when time is up, the process keeps running in the background.\n\
         - The returned `process_id` lets you continue later: call `exec_command` again with the same\n\
           `process_id` to collect new output, or use `write_stdin` to send input (e.g. answering a prompt).\n\
         - Use this for servers, watchers, REPLs, debuggers, or any long-running / interactive command.\n\
         - For short one-shot commands, prefer `shell_exec`.\n\
         **Tips**:\n\
         - A process that never exits (like `cargo watch`) is fine — just leave it running and poll later.\n\
         - To stop a process, use task_terminate (or it dies when the session ends)."
    }

    fn summary(&self, args: &serde_json::Value, _result: &ToolResult) -> String {
        if let Some(cmd) = extract_command(args) {
            let head = cmd.floor_char_boundary(cmd.len().min(60));
            format!("起进程：{}", &cmd[..head])
        } else if let Some(pid) = args.get("process_id").and_then(|v| v.as_u64()) {
            format!("接管进程 {pid}")
        } else {
            "进程操作".to_string()
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: ExecCommandArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let yield_time = Duration::from_millis(args.yield_time_ms.unwrap_or(10_000));

        // 接管已有进程：只收集新输出
        if let Some(pid) = args.process_id {
            let proc = match ctx.resources.exec.get(pid) {
                Some(p) => p,
                None => return ToolResult::soft_error(format!("process_id {pid} 不存在（已结束或被清理）")),
            };
            let out = proc.yield_output(yield_time).await;
            return ToolResult::ok(serde_json::to_string(&out).unwrap_or_default());
        }

        // 起新进程
        let workdir: Option<PathBuf> = args
            .workdir
            .map(PathBuf::from)
            .or_else(|| Some(ctx.env.working_dir.clone()));
        match ctx.resources.exec.spawn(&ctx.ident.session_id, &args.command, workdir.as_deref()).await {
            Ok(pid) => {
                let proc = ctx.resources.exec.get(pid).expect("刚 spawn 的进程必然注册");
                let out = proc.yield_output(yield_time).await;
                ToolResult::ok(serde_json::to_string(&out).unwrap_or_default())
            }
            Err(e) => ToolResult::soft_error(e),
        }
    }
}

impl ShellTool for ExecCommand {
    fn command_target(&self, args: &serde_json::Value) -> Option<String> {
        extract_command(args)
    }
}

// ─── WriteStdin ───────────────────────────────────────────────

pub struct WriteStdin;

#[derive(Deserialize, JsonSchema)]
struct WriteStdinArgs {
    /// Process id returned by exec_command
    process_id: u64,
    /// Text to write to the process's stdin. Empty string polls for new output without writing.
    #[serde(default)]
    chars: Option<String>,
}

#[async_trait]
impl Tool for WriteStdin {
    fn name(&self) -> &str { "write_stdin" }
    fn description(&self) -> &str {
        "Write input to a running exec_command process, or poll its latest output."
    }
    fn input_schema(&self) -> serde_json::Value { schema_for::<WriteStdinArgs>() }
    fn prompt(&self) -> &str {
        "Interact with a running `exec_command` process.\n\
         **When to use**: Answer an interactive prompt (e.g. a REPL or installer asking y/n),\n\
         or poll a long-running process for new output.\n\
         **Behavior**:\n\
         - `chars` is written to the process's stdin (newline NOT added automatically).\n\
         - An empty `chars` polls for new output without writing anything.\n\
         - The process must still be running; if it exited, you'll get the error."
    }

    fn summary(&self, args: &serde_json::Value, _result: &ToolResult) -> String {
        let pid = args.get("process_id").and_then(|v| v.as_u64()).unwrap_or(0);
        format!("向进程 {pid} 写输入")
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: WriteStdinArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let proc = match ctx.resources.exec.get(args.process_id) {
            Some(p) => p,
            None => return ToolResult::soft_error(format!("process_id {} 不存在（已结束或被清理）", args.process_id)),
        };
        match proc.write_stdin(args.chars.as_deref().unwrap_or("")).await {
            Ok(out) => ToolResult::ok(serde_json::to_string(&out).unwrap_or_default()),
            Err(e) => ToolResult::soft_error(e),
        }
    }
}
