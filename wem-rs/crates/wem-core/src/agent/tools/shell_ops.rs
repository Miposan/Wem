//! ShellOps — Shell 命令执行工具
//!
//! 走 register_shell：command_target 只交出命令事实；命令规则匹配与危险
//! 识别统一由 PermissionEngine 完成。
//! 所有 shell 命令按写操作对待（is_concurrency_safe 默认 false），单独判定。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{ShellTool, Tool, ToolContext, ToolResult, parse_tool_args, schema_for};
use crate::agent::tasks::TaskStatus;

/// 从 args 提取 command 字段
fn extract_command(args: &serde_json::Value) -> Option<String> {
    args.get("command")
        .and_then(|v| v.as_str())
        .map(String::from)
}

fn summary_label(result: &ToolResult) -> &'static str {
    if result.is_error() {
        "失败"
    } else if result.content.starts_with("Started background task")
        || result.content.starts_with("Command is still running")
    {
        "转后台"
    } else {
        "完成"
    }
}

/// 前台等待 5 秒后自动转后台，避免一条长构建阻塞整个 AgentLoop。
const DEFAULT_TIMEOUT_SECS: u64 = 5;
/// 前台等待上限（模型设 timeout_secs 也钳到这一档；超过后转后台）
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
    /// Seconds to wait before a new command moves to the background (default 5,
    /// capped at 300). It keeps running and sends a completion notice.
    #[serde(default)]
    timeout_secs: Option<u64>,
    /// Start the command and return a task handle immediately instead of
    /// waiting. Read output later with `task_output`.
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
    let exe =
        SHELL_OVERRIDE
            .get()
            .and_then(|o| o.as_deref())
            .unwrap_or(if cfg!(target_os = "windows") {
                "powershell"
            } else {
                "sh"
            });
    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = tokio::process::Command::new(exe);
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &wrap_powershell(command),
        ]);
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
    fn name(&self) -> &str {
        "shell_exec"
    }
    fn description(&self) -> &str {
        "Execute a shell command and return output"
    }
    fn input_schema(&self) -> serde_json::Value {
        schema_for::<ShellExecArgs>()
    }
    fn prompt(&self) -> &str {
        "Run a shell command, or continue one that is already running.\n\
         **Three uses** (all through this one tool):\n\
         - `command` — wait up to `timeout_secs`; if it is still running, it moves to\n\
           the background and returns a task id.\n\
         - `command` + `run_in_background: true` — start it and return a handle immediately;\n\
           read output later with `task_output`, and a completion notice arrives when it ends.\n\
         - `process_id` (+ optional `stdin`) — read the process's new output; with `stdin`\n\
           you can answer an interactive prompt or drive a REPL / debugger.\n\
         **When to use**: Build tools, package managers, git, or other CLI utilities.\n\
         **Tips**:\n\
         - Always fill `description`: one short line in the user's language saying what the\n\
           command does and why (it is what the user reads in the UI, instead of raw shell).\n\
         - Working directory is the session's working dir.\n\
         - Default shell: `sh` on Unix, **PowerShell on Windows** — write commands in the\n\
           corresponding syntax (e.g. on Windows use `$_.Name` in ForEach-Object).\n\
         - The default foreground wait is 5s; longer commands automatically become background tasks.\n\
         - Use `run_in_background: true` when you know a command is long and can start\n\
           other work immediately.\n\
         - Do not use a plain command for interactive programs; after it moves to the\n\
           background it cannot receive later stdin.\n\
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
            let label = summary_label(result);
            return format!("{label}：{desc}");
        }
        let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("?");
        let head = cmd.floor_char_boundary(cmd.len().min(60));
        let label = summary_label(result);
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

        // 工作目录：给了就按它（相对路径相对会话工作目录），否则会话工作目录
        let workdir = resolve_workdir(&args, ctx);

        if args.run_in_background {
            let task_id = ctx.resources.background.spawn(
                command.clone(),
                args.description.clone(),
                ctx.ident.session_id.clone(),
                ctx.ident.agent_id.clone(),
                &workdir,
                ctx.env.session_cancel.clone(),
            );
            return ToolResult::ok(format!(
                "Started background task {task_id}. Use task_list to check status and task_output to read output."
            ));
        }

        // 前台命令同样走后台执行体：等待期内完成则直接返回输出；超过等待期
        // 不重启、不杀死，而是把同一任务的句柄交回模型，完成时走统一通知。
        let mut task = ctx.resources.background.spawn_for_foreground(
            command.clone(),
            args.description.clone(),
            ctx.ident.session_id.clone(),
            ctx.ident.agent_id.clone(),
            &workdir,
            ctx.env.session_cancel.clone(),
        );
        let wait = tokio::time::Duration::from_secs(
            args.timeout_secs
                .unwrap_or(DEFAULT_TIMEOUT_SECS)
                .min(MAX_TIMEOUT_SECS),
        );
        tokio::select! {
            completion = &mut task.completion => {
                let Ok(completion) = completion else {
                    return ToolResult::soft_error("Background command watcher stopped".to_string());
                };
                foreground_completion(completion)
            }
            _ = tokio::time::sleep(wait) => {
                let completion_already_arrived = ctx
                    .resources
                    .background
                    .promote_to_background(&task);
                if completion_already_arrived {
                    let Ok(completion) = task.completion.await else {
                        return ToolResult::soft_error(
                            "Background command watcher stopped".to_string(),
                        );
                    };
                    return foreground_completion(completion);
                }
                ToolResult::ok(format!(
                    "Command is still running after {}s; moved to background task {}. \
                     Use task_list to check status, task_output to read output, and \
                     task_terminate to stop it. A completion notice will arrive when it ends.",
                    wait.as_secs(),
                    task.task_id,
                ))
            }
            _ = ctx.env.cancel.cancelled() => {
                stop_task(ctx, &task.task_id).await;
                ToolResult::soft_error("Command cancelled".to_string())
            }
        }
    }
}

fn foreground_completion(
    completion: crate::agent::exec::background::ForegroundCompletion,
) -> ToolResult {
    let successful = matches!(completion.status, TaskStatus::Done { exit: Some(0) });
    if successful {
        ToolResult::ok(completion.output)
    } else {
        ToolResult::soft_error(completion.output)
    }
}

fn resolve_workdir(args: &ShellExecArgs, ctx: &ToolContext) -> std::path::PathBuf {
    args.workdir
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(|w| {
            let p = std::path::Path::new(w);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                ctx.env.working_dir.join(p)
            }
        })
        .unwrap_or_else(|| ctx.env.working_dir.clone())
}

async fn stop_task(ctx: &ToolContext, task_id: &str) {
    let Some(task) =
        ctx.resources
            .tasks
            .find_for_agent(&ctx.ident.session_id, &ctx.ident.agent_id, task_id)
    else {
        return;
    };
    if let Some(stop) = &task.stop {
        stop.stop().await;
    }
}

/// 续读 / 写输入：作用于持久进程执行器里已登记的进程。返回这次读到的新输出
/// （stdin 先写后读）。原 exec_command / write_stdin 两条工具的能力，现在由
/// 同一条命令工具的 process_id / stdin 参数承担
async fn continue_process(pid: u64, stdin: Option<&str>, ctx: &ToolContext) -> ToolResult {
    let Some(proc) = ctx.resources.exec.get(pid) else {
        return ToolResult::soft_error(format!("process_id {pid} 不存在（已结束或被清理）"));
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
        let ctx = crate::agent::tools::test_support::test_ctx(&std::env::temp_dir());
        let out = ShellExec.execute(serde_json::json!({}), &ctx).await;
        let text = format!("{out:?}");
        assert!(text.contains("command"), "错误要说清两种用法: {text}");
        assert!(text.contains("process_id"), "{text}");
    }

    /// 前台命令在等待期内完成：输出直接作为工具结果返回，不产生后台
    /// 完成通知，也不留下长任务登记行。
    #[tokio::test]
    async fn quick_foreground_command_returns_without_duplicate_notice() {
        let ctx = crate::agent::tools::test_support::test_ctx(&std::env::temp_dir());
        let mut notices = ctx.resources.tasks.take_receiver().await.unwrap();
        let command = if cfg!(target_os = "windows") {
            "Write-Output ok"
        } else {
            "echo ok"
        };

        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": command,
                    "description": "验证前台返回",
                }),
                &ctx,
            )
            .await;

        assert!(!out.is_error(), "{out:?}");
        assert!(out.content.contains("ok"), "{out:?}");
        assert!(notices.try_recv().is_err(), "等待期内完成不应再发通知");
        let tasks = ctx
            .resources
            .tasks
            .list_for_agent(&ctx.ident.session_id, &ctx.ident.agent_id);
        assert!(tasks.is_empty(), "快速前台命令不应留下长任务登记行");
    }

    /// 超过前台等待期时不杀命令、不重启命令，而是把同一任务转成后台句柄。
    #[tokio::test]
    async fn slow_foreground_command_moves_to_background() {
        let ctx = crate::agent::tools::test_support::test_ctx(&std::env::temp_dir());
        let command = if cfg!(target_os = "windows") {
            "Start-Sleep -Seconds 15"
        } else {
            "sleep 15"
        };

        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": command,
                    "description": "验证自动转后台",
                    "timeout_secs": 0,
                }),
                &ctx,
            )
            .await;

        assert!(!out.is_error(), "{out:?}");
        assert!(out.content.contains("moved to background task"), "{out:?}");
        let tasks = ctx
            .resources
            .tasks
            .list_for_agent(&ctx.ident.session_id, &ctx.ident.agent_id);
        assert_eq!(tasks.len(), 1, "自动转后台应复用同一个任务登记行");
        let task = &tasks[0];
        assert_eq!(
            task.kind,
            crate::agent::tasks::TaskKind::background_command()
        );
        assert!(!task.status.is_terminal(), "长命令应继续运行");

        if let Some(stop) = &task.stop {
            stop.stop().await;
        }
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
