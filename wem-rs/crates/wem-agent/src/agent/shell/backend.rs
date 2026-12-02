//! Shell backend — 平台进程层：在这个平台上起一条命令。
//!
//! 只管解释器差异（PowerShell / cmd / POSIX）、命令拼装与改写说明。命令的
//! 解析、权限事实与执行编排在 tools/shell_exec；后台任务起进程也用这里。

use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellBackendKind {
    PowerShell,
    Cmd,
    Posix,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellBackend {
    exe: String,
    kind: ShellBackendKind,
    label: String,
}

static SHELL_OVERRIDE: OnceLock<Option<String>> = OnceLock::new();
static SHELL_PROMPT: OnceLock<String> = OnceLock::new();

/// 交给解释器的脚本 + 给模型的改写说明（纯函数产物，便于单测）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScriptPlan {
    /// 真正执行的那段脚本（错误偏好、运算符改写、退出码归一都已并入）
    pub script: String,
    /// 非空 = 这次组装改写过命令，说明必须随工具结果回灌模型——
    /// 改写会改变语义（&& 短路 → ; 顺序），静默改写等于撒谎
    pub note: Option<String>,
}

pub fn set_shell_override(shell: Option<String>) {
    let backend = backend_for(shell.as_deref(), cfg!(target_os = "windows"));
    let _ = SHELL_OVERRIDE.set(shell);
    let _ = SHELL_PROMPT.set(backend.prompt());
}

pub(crate) fn current() -> ShellBackend {
    backend_for(
        SHELL_OVERRIDE.get().and_then(|value| value.as_deref()),
        cfg!(target_os = "windows"),
    )
}

pub(crate) fn current_prompt() -> &'static str {
    SHELL_PROMPT.get_or_init(|| current().prompt()).as_str()
}

fn backend_for(shell: Option<&str>, windows: bool) -> ShellBackend {
    let Some(exe) = shell.map(str::trim).filter(|exe| !exe.is_empty()) else {
        return if windows {
            ShellBackend::new("powershell", ShellBackendKind::PowerShell)
        } else {
            ShellBackend::new("sh", ShellBackendKind::Posix)
        };
    };

    let name = Path::new(exe)
        .file_stem()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| exe.to_ascii_lowercase());
    let kind = match name.as_str() {
        "cmd" => ShellBackendKind::Cmd,
        "powershell" | "pwsh" => ShellBackendKind::PowerShell,
        _ => ShellBackendKind::Posix,
    };
    ShellBackend::new(exe, kind)
}

impl ShellBackend {
    fn new(exe: &str, kind: ShellBackendKind) -> Self {
        let label = match kind {
            ShellBackendKind::PowerShell => "PowerShell".to_string(),
            ShellBackendKind::Cmd => "cmd".to_string(),
            ShellBackendKind::Posix => Path::new(exe)
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .filter(|stem| !stem.is_empty())
                .unwrap_or_else(|| "sh".to_string()),
        };
        Self {
            exe: exe.to_string(),
            kind,
            label,
        }
    }

    fn label(&self) -> &str {
        &self.label
    }

    /// 是否是 Windows PowerShell 5.x：pwsh 是 7+（支持 && / ||，
    /// 错误偏好行为也不同），只有 5.x 需要兜底
    fn is_legacy_powershell(&self) -> bool {
        Path::new(&self.exe)
            .file_stem()
            .map(|stem| stem.to_string_lossy().eq_ignore_ascii_case("powershell"))
            .unwrap_or(false)
    }

    /// 把模型给的命令组装成解释器脚本。PowerShell 的两处差异在这里一次解决：
    /// 错误偏好（原生命令写 stderr 不再被判成终止错误）与逻辑运算符（5.x 不支持）
    pub(crate) fn prepare(&self, command: &str) -> ScriptPlan {
        match self.kind {
            ShellBackendKind::PowerShell => {
                plan_powershell_script(command, self.is_legacy_powershell())
            }
            ShellBackendKind::Cmd | ShellBackendKind::Posix => ScriptPlan {
                script: command.to_string(),
                note: None,
            },
        }
    }

    pub(crate) fn command_args(&self, command: &str) -> Vec<String> {
        self.command_args_with(command, false)
    }

    fn command_args_with(&self, command: &str, interactive: bool) -> Vec<String> {
        match self.kind {
            ShellBackendKind::PowerShell => {
                let mut args = vec!["-NoProfile".into()];
                if !interactive {
                    args.push("-NonInteractive".into());
                }
                args.extend(["-Command".into(), self.prepare(command).script]);
                args
            }
            ShellBackendKind::Cmd => {
                vec!["/D".into(), "/S".into(), "/C".into(), command.to_string()]
            }
            ShellBackendKind::Posix => vec!["-c".into(), command.to_string()],
        }
    }

    fn syntax_hint(&self) -> &'static str {
        match self.kind {
            ShellBackendKind::PowerShell => "Use PowerShell syntax.",
            ShellBackendKind::Cmd => "Use Windows cmd syntax.",
            ShellBackendKind::Posix => "Use POSIX shell syntax.",
        }
    }

    pub(crate) fn runtime_detail(&self) -> String {
        format!("Backend: {} · {}", self.label(), self.syntax_hint())
    }

    fn prompt(&self) -> String {
        format!(
            "Run a shell command.\n\
             **Two ways to run it** (both through this one tool):\n\
             - One-shot — wait up to `timeout_secs` (default 5s, **capped at 10s**——\n\
               the loop is blocked while waiting); still running after that → moves to the\n\
               background and returns a task id.\n\
             - `command` + `run_in_background: true` — start it and return a handle\n\
               immediately; stop it with `task_terminate`.\n\
             **After starting a background command, end your turn and wait for its\n\
             completion notice** (exit status + output tail): the notice wakes you by\n\
             itself, so do not call `task_output` to find out whether it finished.\n\
             Reading its output while it still runs is for a concrete need — it looks hung,\n\
             or you must inspect mid-flight output to decide the next step. For progress set\n\
             `report_every_secs` (1..=3600, background only): it queues elapsed time + output\n\
             tail for your next step. Every background command additionally has a\n\
             fallback reminder — if 30 minutes pass with no notice delivered, you are woken\n\
             once to decide whether to stop it; the reminder never kills the task, and any\n\
             delivered notice resets its clock.\n\
             **When to use**: Build tools, package managers, git, or other CLI utilities.\n\
             **Tips**:\n\
             - Always fill `description`: one short line in the user's language saying what the\n\
               command does and why (it is what the user reads in the UI, instead of raw shell).\n\
             - Working directory is the session's working dir.\n\
             - Current shell backend: `{label}`. {syntax_hint}\n\
             - The default foreground wait is 5s; longer commands automatically become background tasks.\n\
             - Use `run_in_background: true` when you know a command is long and can start\n\
               other work immediately.\n\
             - Never start a background command whose only purpose is waiting or pacing\n\
               yourself (sleep loops are rejected). Time-based reminders belong to the\n\
               `timer` tool.\n\
             - Dangerous commands trigger a confirmation prompt before running — describe the\n\
               consequences when proposing one.\n\
             - Never terminate processes by the image name `wem` / `wem.exe`: the Wem daemon\n\
               hosts this shell and the current session. To restart it, close and reopen the\n\
               client, or terminate one exact PID after proving that it owns the target port.\n\
             - `pty: true` runs the command attached to a terminal (ConPTY / native pty): use it\n\
               only when the command needs one (ssh first connect, `gh auth login`). Feed one-off\n\
               answers with `pty_inputs` (a list of lines, each sent with Enter) — there is no live\n\
               interaction. Without a terminal many tools refuse, and with one their output carries\n\
               terminal colour codes; the result is cleaned of escape sequences either way.\n\
             - For searching files by content use `grep`; by name use `glob` — more reliable than shelling out.",
            label = self.label(),
            syntax_hint = self.syntax_hint(),
        )
    }

    pub(crate) fn build_command(
        &self,
        command: &str,
        working_dir: &std::path::Path,
    ) -> tokio::process::Command {
        let (program, args) = self.program_and_args(command);
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args);
        cmd.current_dir(working_dir);
        cmd
    }

    /// 解释器与它的参数。普通路径（tokio::process 的管道）与 PTY 路径共用这一份
    /// 组装：脚本包装、UTF-8 设定、退出码归一必须一模一样，否则同一条命令在两条
    /// 路上会给出不同的输出与退出码
    pub(crate) fn program_and_args(&self, command: &str) -> (String, Vec<String>) {
        (self.exe.clone(), self.command_args(command))
    }

    /// PTY 路径需要真实交互能力：PowerShell 的 `-NonInteractive` 会让
    /// Read-Host 等提示直接失败，与 pty_inputs 的用途冲突。
    pub(crate) fn program_and_args_for_pty(&self, command: &str) -> (String, Vec<String>) {
        (self.exe.clone(), self.command_args_with(command, true))
    }
}

pub(crate) fn build_shell_command(
    command: &str,
    working_dir: &std::path::Path,
) -> tokio::process::Command {
    current().build_command(command, working_dir)
}

/// 把用户命令包成一段 PowerShell 脚本：强制 UTF-8 输出；5.x 再前置错误偏好
/// （原生命令写 stderr 在本宿主里会被包成 ErrorRecord，错误偏好为 Stop 时
/// 直接升级成 NativeCommandError——输出是对的，却被判成失败）并改写它不支持的
/// 逻辑运算符；最后把对提前截断管道的误报退出码归一到真实原生命令退出码。
fn plan_powershell_script(command: &str, legacy: bool) -> ScriptPlan {
    let (body, note) = if legacy {
        let (rewritten, rewrites) = rewrite_logical_operators(command);
        (rewritten, rewrites.note())
    } else {
        (command.to_string(), None)
    };

    let mut script = String::from("[Console]::OutputEncoding=[Text.Encoding]::UTF8; ");
    if legacy {
        script.push_str("$ErrorActionPreference='Continue'; ");
    }
    if let Some(note) = &note {
        // 改写痕迹留在命令原文里：事后回看脚本仍能看出发生过什么
        script.push_str("# wem: ");
        script.push_str(note);
        script.push('\n');
    }
    script.push_str(&body);
    script.push_str(
        "\n$wemOk = $?; $wemCode = $LASTEXITCODE; \
         if ($null -ne $wemCode) { exit $wemCode } \
         elseif ($wemOk) { exit 0 } else { exit 1 }",
    );
    ScriptPlan { script, note }
}

/// 逻辑运算符改写计数（分开记：说明里要说清哪些被改写了几处）
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct LogicalRewrites {
    and: usize,
    or: usize,
}

impl LogicalRewrites {
    /// 回灌模型的说明；没改写就没有说明
    fn note(self) -> Option<String> {
        let mut found = Vec::new();
        if self.and > 0 {
            found.push(format!("'&&' {} 处", self.and));
        }
        if self.or > 0 {
            found.push(format!("'||' {} 处", self.or));
        }
        if found.is_empty() {
            return None;
        }
        Some(format!(
            "Windows PowerShell 5 不支持 {}，已改写为 ';' 顺序执行（后一条不再等前一条成功）；\
             需要短路语义请把整条命令交给 cmd /c。",
            found.join("、")
        ))
    }
}

/// 把 && / || 改写成 ;：Windows PowerShell 5 把它们当语法错误，整条
/// 命令一行都跑不起来。只动引号外的运算符——git commit -m "a && b" 里的
/// 必须原样保留；here-string 里全是文本，遇到就整体放弃改写。
fn rewrite_logical_operators(command: &str) -> (String, LogicalRewrites) {
    if command.contains("@'") || command.contains("@\"") {
        return (command.to_string(), LogicalRewrites::default());
    }

    let mut out = String::with_capacity(command.len());
    let mut rewrites = LogicalRewrites::default();
    let mut chars = command.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        match quote {
            Some(open) => {
                out.push(ch);
                // 双引号里反引号转义下一个字符
                if open == '"' && ch == '`' {
                    if let Some(escaped) = chars.next() {
                        out.push(escaped);
                    }
                    continue;
                }
                if ch == open {
                    // 同引号连写是转义（'' 与 ""）
                    if chars.peek() == Some(&open) {
                        if let Some(escaped) = chars.next() {
                            out.push(escaped);
                        }
                    } else {
                        quote = None;
                    }
                }
            }
            None => {
                if ch == '\'' || ch == '"' {
                    quote = Some(ch);
                    out.push(ch);
                    continue;
                }
                let is_and = match (ch, chars.peek()) {
                    ('&', Some('&')) => Some(true),
                    ('|', Some('|')) => Some(false),
                    _ => None,
                };
                if let Some(is_and) = is_and {
                    chars.next();
                    if is_and {
                        rewrites.and += 1;
                    } else {
                        rewrites.or += 1;
                    }
                    out.push(';');
                    continue;
                }
                out.push(ch);
            }
        }
    }
    (out, rewrites)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_default_is_powershell_and_unix_default_is_sh() {
        let windows = backend_for(None, true);
        assert_eq!(windows.label(), "PowerShell");
        let unix = backend_for(None, false);
        assert_eq!(unix.label(), "sh");
    }

    #[test]
    fn configured_executable_selects_syntax_family() {
        assert_eq!(backend_for(Some("C:/Tools/bash.exe"), true).label(), "bash");
        assert_eq!(backend_for(Some("pwsh.exe"), false).label(), "PowerShell");
        assert_eq!(backend_for(Some("cmd.exe"), false).label(), "cmd");
    }

    #[test]
    fn pty_powershell_keeps_interactive_prompts_available() {
        let backend = backend_for(Some("powershell"), true);
        let (_, normal) = backend.program_and_args("Read-Host answer");
        let (_, pty) = backend.program_and_args_for_pty("Read-Host answer");
        assert!(normal.iter().any(|arg| arg == "-NonInteractive"));
        assert!(!pty.iter().any(|arg| arg == "-NonInteractive"));
    }

    #[test]
    fn prompt_names_the_actual_backend() {
        let prompt = backend_for(Some("bash"), true).prompt();
        assert!(prompt.contains("Current shell backend: `bash`"), "{prompt}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn powershell_backend_normalizes_exit_code() {
        let backend = backend_for(Some("powershell"), true);
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let cmd = backend.build_command("echo hi", dir.path());
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let script = args.last().expect("script argument");
        assert!(script.contains("exit $wemCode"), "{script}");
    }

    /// Windows PowerShell 5 前置错误偏好：原生命令写 stderr 不再升级成
    /// NativeCommandError（输出是对的，却被判成失败）；pwsh 7 不需要
    #[test]
    fn legacy_powershell_continues_on_stderr_output() {
        let legacy = backend_for(Some("powershell"), true).prepare("git status");
        assert!(
            legacy.script.contains("$ErrorActionPreference='Continue'"),
            "{}",
            legacy.script
        );

        let modern = backend_for(Some("pwsh"), true).prepare("git status");
        assert!(
            !modern.script.contains("$ErrorActionPreference"),
            "{}",
            modern.script
        );
        assert!(modern.script.contains("git status"), "{}", modern.script);
    }

    /// PS5 不支持 && / ||：整条命令一行都跑不起来，组装时改写成 ';'，
    /// 并且把「改写过了、短路语义没了」回灌给模型 + 留在命令原文里
    #[test]
    fn legacy_powershell_rewrites_logical_operators_and_reports_it() {
        let plan = backend_for(Some("powershell"), true).prepare("cargo build && cargo test");
        assert!(
            plan.script.contains("cargo build ; cargo test"),
            "{}",
            plan.script
        );
        let note = plan.note.expect("改写必须回灌说明");
        assert!(note.contains("cmd /c"), "建议要给 cmd /c 出路: {note}");
        assert!(
            plan.script.contains("# wem: "),
            "改写痕迹要留在脚本里: {}",
            plan.script
        );
    }

    /// 引号里的 && 是文本：git commit -m "fix && polish" 必须原样保留
    #[test]
    fn quoted_operators_are_left_alone() {
        let plan = backend_for(Some("powershell"), true)
            .prepare("git commit -m \"fix && polish\" && git push");
        assert!(plan.script.contains("\"fix && polish\""), "{}", plan.script);
        assert!(plan.script.contains("; git push"), "{}", plan.script);
    }

    /// here-string 里全是文本：宁可整体不改写，也不破坏内容
    #[test]
    fn here_string_disables_the_rewrite() {
        let command = "@'\na && b\n'@ | Write-Output";
        let plan = backend_for(Some("powershell"), true).prepare(command);
        assert!(plan.script.contains("a && b"), "{}", plan.script);
        assert_eq!(plan.note, None);
    }

    /// pwsh 7 与 posix 后端原样透传：没有 Windows 5.x 专属的改写
    #[test]
    fn other_backends_pass_the_command_through() {
        let posix = backend_for(Some("bash"), true).prepare("a && b");
        assert_eq!(posix.script, "a && b");
        assert_eq!(posix.note, None);

        let modern = backend_for(Some("pwsh"), true).prepare("a && b || c");
        assert!(modern.script.contains("a && b || c"), "{}", modern.script);
        assert_eq!(modern.note, None);
    }
}
