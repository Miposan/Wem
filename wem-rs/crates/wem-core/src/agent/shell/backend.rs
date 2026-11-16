//! Shell backend — 平台与配置对应的解释器启动方式。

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

    pub(crate) fn program(&self) -> &str {
        &self.exe
    }

    pub(crate) fn command_args(&self, command: &str) -> Vec<String> {
        match self.kind {
            ShellBackendKind::PowerShell => vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                wrap_powershell(command),
            ],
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
            "Run a shell command, or continue one that is already running.\n\
             **Three uses** (all through this one tool):\n\
             - `command` — wait up to `timeout_secs` (default 5s, **capped at 10s**——\n\
               the loop is blocked while waiting); still running after that → moves to the\n\
               background and returns a task id, poll it with `task_output`.\n\
             - `command` + `run_in_background: true` — start it and return a handle immediately;\n\
               read output later with `task_output`, and a completion notice arrives when it ends.\n\
             - `process_id` (+ optional `stdin`) — read the process's new output; with `stdin`\n\
               you can answer an interactive prompt or drive a REPL / debugger.\n\
             **When to use**: Build tools, package managers, git, or other CLI utilities.\n\
             **Tips**:\n\
             - Always fill `description`: one short line in the user's language saying what the\n\
               command does and why (it is what the user reads in the UI, instead of raw shell).\n\
             - Working directory is the session's working dir.\n\
             - Current shell backend: `{label}`. {syntax_hint}\n\
             - The default foreground wait is 5s; longer commands automatically become background tasks.\n\
             - Use `run_in_background: true` when you know a command is long and can start\n\
               other work immediately.\n\
             - Do not use a plain command for interactive programs; after it moves to the\n\
               background it cannot receive later stdin.\n\
             - Dangerous commands trigger a confirmation prompt before running — describe the\n\
               consequences when proposing one.\n\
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
        let mut cmd = tokio::process::Command::new(&self.exe);
        cmd.args(self.command_args(command));
        cmd.current_dir(working_dir);
        cmd
    }
}

pub(crate) fn build_shell_command(
    command: &str,
    working_dir: &std::path::Path,
) -> tokio::process::Command {
    current().build_command(command, working_dir)
}

/// 把用户命令包成一段 PowerShell 脚本：强制 UTF-8 输出，并把 PowerShell
/// 对提前截断管道的误报退出码归一到真实原生命令退出码。
fn wrap_powershell(command: &str) -> String {
    format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; {command}\n\
         $wemOk = $?; $wemCode = $LASTEXITCODE; \
         if ($null -ne $wemCode) {{ exit $wemCode }} \
         elseif ($wemOk) {{ exit 0 }} else {{ exit 1 }}"
    )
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
    fn prompt_names_the_actual_backend() {
        let prompt = backend_for(Some("bash"), true).prompt();
        assert!(prompt.contains("Current shell backend: `bash`"), "{prompt}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn powershell_backend_normalizes_exit_code() {
        let backend = backend_for(Some("powershell"), true);
        let cmd = backend.build_command("echo hi", &std::env::temp_dir());
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let script = args.last().expect("script argument");
        assert!(script.contains("exit $wemCode"), "{script}");
    }
}
