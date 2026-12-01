//! Shell invocation — 模型输入的严格解析。

use schemars::JsonSchema;
use serde::Deserialize;

/// 周期进度间隔的合法区间（秒）：太密等于刷屏，太稀等于没有
const REPORT_EVERY_SECS: std::ops::RangeInclusive<u64> = 1..=3600;

#[derive(Deserialize, JsonSchema)]
pub(crate) struct ShellExecArgs {
    /// The shell command to run.
    #[serde(default)]
    pub command: Option<String>,
    /// One-line description of what this command does and why (it is what the
    /// user reads in the UI, instead of raw shell).
    #[serde(default)]
    pub description: Option<String>,
    /// Seconds to wait before the command moves to the background.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Start the command and return a task handle immediately.
    #[serde(default)]
    pub run_in_background: bool,
    /// 周期进度上报间隔（秒，1..=3600）：跑长任务时让任务每这么多秒把
    /// 「已运行时长 + 输出尾部」作为进度消息送回，不必轮询 task_output。
    /// 只在 run_in_background 时生效；缺省不开
    #[serde(default)]
    pub report_every_secs: Option<u64>,
    /// Working directory for the command.
    #[serde(default)]
    pub workdir: Option<String>,
    /// 让命令以为自己接在终端上（Windows ConPTY / Unix 原生 pty）。
    /// 只在命令需要终端时才用：ssh 首连、gh auth login 这类；默认走普通管道
    #[serde(default)]
    pub pty: bool,
    /// 预设应答：按顺序写进 PTY，每条自动补一个回车。不支持实时交互——
    /// 用户终端的 stdin 不接进来，这里只放 ssh 首连的 yes、登录选项这类回应
    #[serde(default)]
    pub pty_inputs: Vec<String>,
}

/// 一次调用的形态。当前只有「跑一条新命令」一种；将来若引入持久的交互
/// 进程，在枚举里加变体、由解析层分发，执行端与工具面对称扩展。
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
        /// 走 PTY 路径（其余参数含义不变）
        pty: bool,
        /// PTY 下的预设应答（按顺序写入）
        pty_inputs: Vec<String>,
    },
}

pub(crate) fn parse_invocation(value: serde_json::Value) -> Result<ShellInvocation, String> {
    let args: ShellExecArgs = crate::agent::tools::parse_tool_args(value)?;
    ShellInvocation::try_from(args)
}

impl TryFrom<ShellExecArgs> for ShellInvocation {
    type Error = String;

    fn try_from(args: ShellExecArgs) -> Result<Self, String> {
        let Some(command) = non_empty(args.command) else {
            return Err("必须提供 command（要执行的 shell 命令）".into());
        };
        let Some(description) = non_empty(args.description) else {
            return Err("运行命令必须提供 description（给用户看的一行说明）".into());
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
        // 普通路径没有 stdin 可写：pty_inputs 给了却没开 pty，是「以为写了其实
        // 没写」——宁可报错，也不能静默丢掉模型的意图
        if !args.pty && !args.pty_inputs.is_empty() {
            return Err("pty_inputs 只在 pty: true 时才有地方写（普通路径没有终端输入）".into());
        }
        Ok(Self::Start {
            command,
            description,
            workdir: non_empty(args.workdir),
            timeout_secs: args.timeout_secs,
            run_in_background: args.run_in_background,
            report_every_secs: args.report_every_secs,
            pty: args.pty,
            pty_inputs: args.pty_inputs,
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
    fn start_requires_command_and_description() {
        assert!(
            parse_invocation(serde_json::json!({}))
                .unwrap_err()
                .contains("command")
        );
        assert!(
            parse_invocation(serde_json::json!({"command": "echo hi"}))
                .unwrap_err()
                .contains("description")
        );
    }

    #[test]
    fn report_every_secs_is_range_checked() {
        let error = parse_invocation(serde_json::json!({
            "command": "cargo build",
            "description": "build",
            "report_every_secs": 0
        }))
        .unwrap_err();
        assert!(error.contains("report_every_secs"), "{error}");
    }

    /// pty_inputs 只在 PTY 路径上有去处：给了却没开 pty 要说清，不能静默丢
    #[test]
    fn pty_inputs_require_pty() {
        let error = parse_invocation(serde_json::json!({
            "command": "ssh host",
            "description": "首连",
            "pty_inputs": ["yes"]
        }))
        .unwrap_err();
        assert!(error.contains("pty"), "{error}");

        let parsed = parse_invocation(serde_json::json!({
            "command": "ssh host",
            "description": "首连",
            "pty": true,
            "pty_inputs": ["yes"]
        }))
        .expect("pty: true 时不应答也能解析");
        assert!(matches!(
            parsed,
            ShellInvocation::Start {
                pty: true,
                pty_inputs,
                ..
            } if pty_inputs == vec!["yes".to_string()]
        ));
    }
}
