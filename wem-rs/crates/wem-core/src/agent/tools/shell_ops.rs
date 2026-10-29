//! ShellOps — Shell 命令执行工具
//!
//! 走 register_shell：command_target 供权限引擎做命令规则匹配，
//! verdict 走危险识别器（tools::danger），命中降级成询问。
//! 所有 shell 命令按写操作对待（is_concurrency_safe 默认 false），单独判定。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{ShellTool, Tool, ToolContext, ToolResult, schema_for, parse_tool_args};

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
/// 让一个卡死命令把整个 agent loop 锁死，用户只能靠 Ctrl+C 硬杀）
const MAX_TIMEOUT_SECS: u64 = 300;

pub struct ShellExec;

#[derive(Deserialize, JsonSchema)]
struct ShellExecArgs {
    /// Shell command to execute. Required to start a new command; omit when
    /// continuing an existing process with `process_id`.
    #[serde(default)]
    command: Option<String>,
    /// One-line natural-language description of what this command does and why,
    /// shown to the user in the tool card (e.g. "Run the test suite",
    /// "List files under src/"). Write it in the user's language, describe the
    /// intent — not the syntax. Keep it under ~10 words. Fill it when starting
    /// a command.
    #[serde(default)]
    description: Option<String>,
    /// Continue an existing process (handle returned by an earlier call):
    /// returns its new output since the last read. Combine with `stdin` to also
    /// write input to it (answering a prompt, driving a REPL).
    #[serde(default)]
    process_id: Option<u64>,
    /// Text written to the process stdin before reading (needs `process_id`).
    /// Newline is NOT added automatically — include "\n" to submit a line.
    #[serde(default)]
    stdin: Option<String>,
    /// Seconds to wait for a new command (default 30, capped at 300). On timeout
    /// the process is killed.
    #[serde(default)]
    timeout_secs: Option<u64>,
    /// Start the command and return a process handle immediately instead of
    /// waiting. Read output later with `process_id` (or `task_output`).
    #[serde(default)]
    run_in_background: bool,
    /// Working directory (relative to the session working dir, or absolute).
    /// Default: session working dir.
    #[serde(default)]
    workdir: Option<String>,
}

/// 配置的 shell 覆盖（wem.json [agent].shell；init 时注入一次——变更需重启）。
/// 只换可执行文件，参数模板不变（Windows 的 -Command / Unix 的 -c）——
/// cmd 一类语法不同的解释器不支持
static SHELL_OVERRIDE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// daemon 初始化时调用（wem-core 不读配置文件——由装配方注入）
pub fn set_shell_override(shell: Option<String>) {
    let _ = SHELL_OVERRIDE.set(shell);
}

/// 构造跨平台 shell 命令（前台 shell_exec 与后台任务共用）。
/// Windows 默认 shell 用 PowerShell（现代 Windows 默认；cmd /C 的引号解析会破坏
/// $_.Name 等 PowerShell 语法——实测 cmd 包装后命令变成文本回显、$_ 丢失）；
/// 两处 Windows 特有偏差由 wrap_powershell 抹平，Unix 侧原样 `sh -c`。
pub(crate) fn build_shell_command(
    command: &str,
    working_dir: &std::path::Path,
) -> tokio::process::Command {
    let exe = SHELL_OVERRIDE
        .get()
        .and_then(|o| o.as_deref())
        .unwrap_or(if cfg!(target_os = "windows") { "powershell" } else { "sh" });
    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = tokio::process::Command::new(exe);
        c.args(["-NoProfile", "-NonInteractive", "-Command", &wrap_powershell(command)]);
        c
    } else {
        let mut c = tokio::process::Command::new(exe);
        c.arg("-c").arg(command);
        c
    };
    cmd.current_dir(working_dir);
    cmd
}

/// 把用户命令包成一段 PowerShell 脚本。直接交给 powershell -Command 会有两处偏差，
/// 在此一并抹平（这就是「包装」的全部理由）：
///
/// 1. 输出编码：PowerShell 默认按本地代码页往管道写，中文会变 GBK 乱码——先设
///    UTF-8。
/// 2. 退出码：`native | Select-Object -First N` 这类**提前截断上游管道**的组合，
///    PowerShell 会把进程退出码误报成 1（成功的 cargo check 因此被判失败，工具
///    结果里出现「exit code 1」）。脚本末尾显式 exit 覆盖它——有原生命令就回传
///    它自己的 $LASTEXITCODE，纯 cmdlet 脚本（无原生退出码）才用 $? 判成败。
fn wrap_powershell(command: &str) -> String {
    format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; {command}\n\
         $wemOk = $?; $wemCode = $LASTEXITCODE; \
         if ($null -ne $wemCode) {{ exit $wemCode }} \
         elseif ($wemOk) {{ exit 0 }} else {{ exit 1 }}"
    )
}

#[async_trait]
impl Tool for ShellExec {
    fn name(&self) -> &str { "shell_exec" }
    fn description(&self) -> &str { "Execute a shell command and return output" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<ShellExecArgs>() }
    fn prompt(&self) -> &str {
        "Run a shell command, or continue one that is already running.\n\
         **Three uses** (all through this one tool):\n\
         - `command` — run a command and wait for it (default 30s; on timeout it is killed).\n\
         - `command` + `run_in_background: true` — start it and return a handle immediately;\n\
           read output later with `process_id`, and a completion notice arrives when it ends.\n\
         - `process_id` (+ optional `stdin`) — read the process's new output; with `stdin`\n\
           you can answer an interactive prompt or drive a REPL / debugger.\n\
         **When to use**: Build tools, package managers, git, or other CLI utilities.\n\
         **Tips**:\n\
         - Always fill `description`: one short line in the user's language saying what the\n\
           command does and why (it is what the user reads in the UI, instead of raw shell).\n\
         - Working directory is the session's working dir.\n\
         - Default shell: `sh` on Unix, **PowerShell on Windows** — write commands in the\n\
           corresponding syntax (e.g. on Windows use `$_.Name` in ForEach-Object).\n\
         - Default timeout 30s; use `timeout_secs` for long-running commands.\n\
         - Long builds/tests: set `run_in_background: true` to get a task id immediately;\n\
           a completion notice (with output tail) arrives when it finishes.\n\
         - Avoid interactive commands (they hang until timeout).\n\
         - Dangerous commands (rm -rf, git push --force, etc.) trigger a confirmation\n\
           prompt before running — describe the consequences when proposing one.\n\
         - For searching files by content use `grep`; by name use `glob` — more reliable than shelling out."
    }

    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        // 模型给的「一句话说明」优先：卡片标题是命令，摘要行说人话——
        // 收起状态下用户读到的就是这一行
        if let Some(desc) = args
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let label = if result.is_error() { "失败" } else { "完成" };
            return format!("{label}：{desc}");
        }
        let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("?");
        let head = cmd.floor_char_boundary(cmd.len().min(60));
        let label = if result.is_error() { "失败" } else { "完成" };
        format!("运行 {label}：{}", &cmd[..head])
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: ShellExecArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };

        // 一、续读 / 写输入：给了 process_id 就是操作已有进程（不再起新进程，
        // 也不再过危险判定——命令在起它的那一次已经判定过了）
        if let Some(pid) = args.process_id {
            return continue_process(pid, args.stdin.as_deref(), ctx).await;
        }

        // 二、起新命令：command 必填
        let command = args
            .command
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string);
        let Some(command) = command else {
            return ToolResult::error(
                "给 command 起一条新命令，或用 process_id 续读已有进程".to_string(),
            );
        };

        // 后台模式：spawn 后立即返回 task_id，完成时通知（状态经 task_list、输出经 task_output 查）。
        // 持会话令牌（02 阶段四）：轮级中断/主 agent 让出不带走后台任务，
        // 会话销毁时任务随会话终止
        if args.run_in_background {
            let task_id = ctx.resources.background.spawn(
                command.clone(),
                args.description.clone(),
                ctx.ident.session_id.clone(),
                ctx.ident.agent_id.clone(),
                &ctx.env.working_dir,
                ctx.env.session_cancel.clone(),
            );
            return ToolResult::ok(format!(
                "Started background task {task_id}. Use task_list to check status and task_output to read output."
            ));
        }

        // 超时钳制到上限：模型设超长 timeout_secs 不再合法（见 MAX_TIMEOUT_SECS）
        let timeout = tokio::time::Duration::from_secs(args.timeout_secs.unwrap_or(30).min(MAX_TIMEOUT_SECS));
        // 工作目录：给了就按它（相对路径相对会话工作目录），否则会话工作目录
        let workdir = match args.workdir.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
            Some(w) => {
                let p = std::path::Path::new(w);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    ctx.env.working_dir.join(p)
                }
            }
            None => ctx.env.working_dir.clone(),
        };
        let mut cmd = build_shell_command(&command, &workdir);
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
                        Err(e) => return ToolResult::soft_error(format!("Failed to wait: {}", e)),
                    },
                    _ = ctx.env.cancel.cancelled() => {
                        if let Some(pid) = pid {
                            kill_process_tree(pid);
                        }
                        return ToolResult::soft_error("Command cancelled".to_string());
                    }
                    _ = tokio::time::sleep(timeout) => {
                        // 超时：按 pid 终止进程树（防孤儿，如卡住的 npm install 卡住）
                        if let Some(pid) = pid {
                            kill_process_tree(pid);
                        }
                        return ToolResult::soft_error(format!(
                            "Command timed out after {}s (process killed)",
                            timeout.as_secs()
                        ));
                    }
                }
            }
            Err(e) => return ToolResult::soft_error(format!("Failed to execute: {}", e)),
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            ToolResult::ok(stdout.to_string())
        } else {
            ToolResult::soft_error(format!(
                "exit code {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                output.status.code().unwrap_or(-1),
                stdout,
                stderr,
            ))
        }
    }
}

/// 续读 / 写输入：作用于持久进程执行器里已登记的进程。返回这次读到的新输出
/// （stdin 先写后读）。原 exec_command / write_stdin 两条工具的能力，现在由
/// 同一条命令工具的 process_id / stdin 参数承担
async fn continue_process(pid: u64, stdin: Option<&str>, ctx: &ToolContext) -> ToolResult {
    let Some(proc) = ctx.resources.exec.get(pid) else {
        return ToolResult::soft_error(format!(
            "process_id {pid} 不存在（已结束或被清理）"
        ));
    };
    match proc.write_stdin(stdin.unwrap_or("")).await {
        Ok(out) => ToolResult::ok(serde_json::to_string(&out).unwrap_or_default()),
        Err(e) => ToolResult::soft_error(e),
    }
}

impl ShellTool for ShellExec {
    fn command_target(&self, args: &serde_json::Value) -> Option<String> {
        extract_command(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::Tool;

    /// 命令只有一条工具：exec_command / write_stdin 已并入 shell_exec。
    /// 工具名越少，模型选择越少、请求前缀越稳
    #[test]
    fn shell_tool_family_is_one_name() {
        let names = crate::agent::tools::ToolRegistry::new().all_names();
        assert!(names.iter().any(|n| n == "shell_exec"));
        for gone in ["exec_command", "write_stdin"] {
            assert!(
                !names.iter().any(|n| n == gone),
                "{gone} 应已退役，实际工具表: {names:?}"
            );
        }
    }

    /// 命令只有这一条工具：三种用法（跑一条 / 后台 / 续读写输入）都在它的
    /// 参数面上。command 因此**不是必填**——续读时只给 process_id
    #[test]
    fn unified_schema_covers_all_three_uses() {
        let schema = ShellExec.input_schema();
        let props = schema.get("properties").expect("有 properties");
        for key in [
            "command",
            "description",
            "process_id",
            "stdin",
            "timeout_secs",
            "run_in_background",
            "workdir",
        ] {
            assert!(props.get(key).is_some(), "schema 少了 {key}: {props}");
        }
        let required = schema.get("required").and_then(|r| r.as_array());
        assert!(
            required.is_none_or(|r| !r.iter().any(|v| v == "command")),
            "command 不该是必填（续读调用只给 process_id）"
        );
    }

    /// 既没给 command 也没给 process_id：说清楚该怎么调，不要静默
    #[tokio::test]
    async fn call_without_command_or_process_id_is_explained() {
        let ctx = crate::agent::tools::test_support::test_ctx(&std::env::temp_dir(), None);
        let out = ShellExec.execute(serde_json::json!({}), &ctx).await;
        let text = format!("{out:?}");
        assert!(text.contains("command"), "错误要说清两种用法: {text}");
        assert!(text.contains("process_id"), "{text}");
    }

    /// Windows 包装命令必须以「退出码归一」收尾：PowerShell 在管道被
    /// Select-Object -First 提前截断时会把成功命令误报成 exit 1（成功的
    /// cargo check 被判失败），靠显式 exit $LASTEXITCODE 纠正
    #[cfg(target_os = "windows")]
    #[test]
    fn shell_wrapper_normalizes_exit_code() {
        let cmd = build_shell_command("echo hi", &std::env::temp_dir());
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let script = args.last().expect("应带 -Command 脚本参数");
        assert!(script.contains("exit $wemCode"), "缺退出码归一: {script}");
    }

    /// Windows：普通成功命令仍报成功（归一逻辑不误伤）
    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn successful_command_reports_success() {
        let mut cmd = build_shell_command("echo ok", &std::env::temp_dir());
        let out = cmd.output().await.expect("应能执行");
        assert!(
            out.status.success(),
            "成功命令不该被判失败: {:?}",
            out.status.code()
        );
    }
}
