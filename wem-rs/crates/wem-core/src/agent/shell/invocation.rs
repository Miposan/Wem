//! Shell invocation — 模型输入的严格二选一解析。

use schemars::JsonSchema;
use serde::Deserialize;

/// 周期进度间隔的合法区间（秒）：太密等于刷屏，太稀等于没有
const REPORT_EVERY_SECS: std::ops::RangeInclusive<u64> = 1..=3600;

#[derive(Deserialize, JsonSchema)]
pub(crate) struct ShellExecArgs {
    /// Shell command to execute. Required to start a new command; omit when
    /// continuing an existing process with `process_id`.
    #[serde(default)]
    pub command: Option<String>,
    /// One-line description of what this command does and why. Required when
    /// starting a new command; omitted when continuing a process.
    #[serde(default)]
    pub description: Option<String>,
    /// Continue an existing process and return its new output.
    #[serde(default)]
    pub process_id: Option<u64>,
    /// Bytes written to the process stdin before reading new output.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Seconds to wait before a new command moves to the background.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Start a new command and return a task handle immediately.
    #[serde(default)]
    pub run_in_background: bool,
    /// 周期进度上报间隔（秒，1..=3600）：跑长任务时让任务每这么多秒把
    /// 「已运行时长 + 输出尾部」作为进度消息送回，不必轮询 task_output。
    /// 只在 run_in_background 时生效；缺省不开
    #[serde(default)]
    pub report_every_secs: Option<u64>,
    /// Working directory for a new command.
    #[serde(default)]
    pub workdir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShellInvocation {
    Start {
        command: String,
        description: String,
        workdir: Option<String>,
        timeout_secs: Option<u64>,
        run_in_background: bool,
        /// 后台任务的周期进度间隔（秒）；None = 不报
        report_every_secs: Option<u64>,
    },
    Continue {
        process_id: u64,
        stdin: Option<String>,
    },
}

pub(crate) fn parse_invocation(value: serde_json::Value) -> Result<ShellInvocation, String> {
    let args: ShellExecArgs = crate::agent::tools::parse_tool_args(value)?;
    ShellInvocation::try_from(args)
}

impl TryFrom<ShellExecArgs> for ShellInvocation {
    type Error = String;

    fn try_from(args: ShellExecArgs) -> Result<Self, String> {
        if args.command.is_some() && args.process_id.is_some() {
            return Err("command 与 process_id 只能二选一".into());
        }
        if args.stdin.is_some() && args.command.is_some() {
            return Err("stdin 只能搭配 process_id 使用".into());
        }

        if let Some(process_id) = args.process_id {
            if args.description.is_some() {
                return Err("续写 process_id 时不需要 description".into());
            }
            if args.workdir.is_some() {
                return Err("workdir 只能在启动新命令时使用".into());
            }
            if args.timeout_secs.is_some() {
                return Err("timeout_secs 只能在启动新命令时使用".into());
            }
            if args.run_in_background {
                return Err("run_in_background 只能在启动新命令时使用".into());
            }
            if args.report_every_secs.is_some() {
                return Err("report_every_secs 只能在启动新命令时使用".into());
            }
            return Ok(Self::Continue {
                process_id,
                stdin: args.stdin,
            });
        }

        let Some(command) = non_empty(args.command) else {
            return Err("给 command 起一条新命令，或用 process_id 续读已有进程".into());
        };
        let Some(description) = non_empty(args.description) else {
            return Err("运行新命令必须提供 description；续读 process_id 时不需要".into());
        };
        if let Some(secs) = args.report_every_secs
            && !REPORT_EVERY_SECS.contains(&secs)
        {
            return Err(format!(
                "report_every_secs 取值 {}..={} 秒（给的是 {secs}）",
                REPORT_EVERY_SECS.start(),
                REPORT_EVERY_SECS.end()
            ));
        }
        Ok(Self::Start {
            command,
            description,
            workdir: non_empty(args.workdir),
            timeout_secs: args.timeout_secs,
            run_in_background: args.run_in_background,
            report_every_secs: args.report_every_secs,
        })
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_and_continue_are_mutually_exclusive() {
        let both = parse_invocation(serde_json::json!({
            "command": "echo hi",
            "process_id": 1,
            "description": "run"
        }))
        .unwrap_err();
        assert_eq!(both, "command 与 process_id 只能二选一");

        let continuation = parse_invocation(serde_json::json!({
            "process_id": 7,
            "stdin": "answer\n"
        }))
        .unwrap();
        assert_eq!(
            continuation,
            ShellInvocation::Continue {
                process_id: 7,
                stdin: Some("answer\n".into()),
            }
        );
    }

    #[test]
    fn start_requires_description_and_rejects_mixed_fields() {
        assert!(
            parse_invocation(serde_json::json!({"command": "echo hi"}))
                .unwrap_err()
                .contains("description")
        );
        assert!(
            parse_invocation(serde_json::json!({
                "process_id": 1,
                "timeout_secs": 2
            }))
            .unwrap_err()
            .contains("timeout_secs")
        );
    }
}
