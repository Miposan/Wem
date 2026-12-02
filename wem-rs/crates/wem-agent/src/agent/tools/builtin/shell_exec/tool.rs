//! shell_exec 工具本体：声明、输入策略、Tool 与 ShellTool 实现、注册入口。

use async_trait::async_trait;

use crate::agent::shell::current_prompt;
use crate::agent::tools::{ShellTool, Tool, ToolContext, ToolResult, schema_for};

use super::args::{ShellExecArgs, parse_invocation};

pub(crate) struct ShellExec;

/// 纯等待到这个秒数就拒绝：拿 shell 当定时器用是反面用法（脚本内部的
/// 短等待如 sleep 0.4 属正常技巧，放行）
const PURE_WAIT_REJECT_SECS: f64 = 2.0;

fn summary_label(result: &ToolResult) -> &'static str {
    if result.is_error() {
        "失败"
    } else if result.content.starts_with("Background task")
        || result.content.starts_with("Still running")
    {
        "转后台"
    } else {
        "完成"
    }
}

#[async_trait]
impl Tool for ShellExec {
    fn aliases(&self) -> &'static [&'static str] {
        &[
            "bash",
            "sh",
            "shell",
            "exec",
            "execute",
            "executecommand",
            "runshellcommand",
            "runcommand",
            "terminal",
            "run",
        ]
    }

    fn name(&self) -> &str {
        "shell_exec"
    }

    fn description(&self) -> &str {
        "Execute a shell command and return output; on a long background task set \
         report_every_secs to receive periodic progress — every background \
         command also carries a 30-minute silence reminder"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<ShellExecArgs>()
    }

    fn prompt(&self) -> &str {
        current_prompt()
    }

    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        if let Some(description) = args
            .get("description")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|description| !description.is_empty())
        {
            return format!("{}：{description}", summary_label(result));
        }

        let command = args
            .get("command")
            .and_then(|value| value.as_str())
            .unwrap_or("?");
        let head = command.floor_char_boundary(command.len().min(60));
        format!("运行 {}：{}", summary_label(result), &command[..head])
    }

    fn validate_input(&self, args: &serde_json::Value) -> Result<(), String> {
        parse_invocation(args.clone()).map(|_| ())
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        // daemon 就是当前 shell 的宿主。按镜像名批量结束 wem 会把正在
        // 执行这条命令的 daemon 和会话一起杀掉，命令之后再无接收端。
        // 精确 PID 仍允许，供用户明确指定要收走的那个 daemon。
        if let Some(command) = args.get("command").and_then(|value| value.as_str())
            && kills_wem_by_image_name(command)
        {
            return ToolResult::error(
                "已拒绝按进程名结束 wem：当前 shell 由 Wem daemon 托管，批量结束会把 daemon、\
                 当前会话和这条工具调用一起杀掉。\n\n\
                 只重启指定的内核时，请先按端口找到精确 PID，再只终止那个 PID；\
                 或者关闭客户端后从外部重新启动。",
            );
        }
        // 纯等待命令一律拒绝：后台任务跑完会自己发完成通知（结束本轮等它
        // 叫醒即可），时间型提醒有 timer 工具——用 sleep 干等只会白占一轮
        if let Some(secs) = args
            .get("command")
            .and_then(|value| value.as_str())
            .and_then(pure_wait_secs)
            .filter(|secs| *secs >= PURE_WAIT_REJECT_SECS)
        {
            return ToolResult::soft_error(format!(
                "不要用 sleep 等任务：后台任务完成会自动通知（结束本轮等它叫醒即可）；\
                 时间型提醒请用 timer 工具。\n\n这条命令只是在等 {secs} 秒（纯等待），已拒绝执行。"
            ));
        }
        let invocation = match parse_invocation(args) {
            Ok(invocation) => invocation,
            Err(error) => return ToolResult::error(error),
        };
        super::exec::execute_invocation(invocation, ctx).await
    }
}

impl ShellTool for ShellExec {
    fn command_target(&self, args: &serde_json::Value) -> Option<String> {
        super::facts::command_target(args)
    }
}

/// 是否按镜像名批量结束 `wem` / `wem.exe`。
///
/// 只识别明确的「名称 + 批量终止」组合；`Get-Process -Name wem` 这种
/// 只读查询、以及 `Stop-Process -Id 123` 这种精确 PID 操作都放行。
fn kills_wem_by_image_name(command: &str) -> bool {
    let normalized = command
        .to_ascii_lowercase()
        .replace(['\''], "")
        .replace('"', "");
    let tokens: Vec<&str> = normalized
        .split(|ch: char| {
            ch.is_whitespace() || matches!(ch, ',' | ';' | '|' | '&' | '(' | ')' | '{' | '}')
        })
        .filter(|token| !token.is_empty())
        .collect();

    let names_wem = tokens.iter().any(|token| {
        token
            .trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '*')
            .trim_end_matches('*')
            .trim_end_matches(".exe")
            == "wem"
    });
    let explicit_name_killer = tokens.iter().any(|token| {
        matches!(
            token.trim_end_matches(".exe"),
            "stop-process" | "spps" | "taskkill"
        )
    });
    let implicit_name_killer = tokens
        .iter()
        .any(|token| matches!(token.trim_end_matches(".exe"), "killall" | "pkill"));
    let has_name_selector = implicit_name_killer
        || tokens
            .iter()
            .any(|token| matches!(*token, "-name" | "-processname" | "/im"));

    names_wem && has_name_selector && (explicit_name_killer || implicit_name_killer)
}

// ─── 纯等待命令识别 ────────────────────────────────────────────

/// 命令是不是「纯等待」：是则返回最长的一段等待秒数。
///
/// 判定放宽（宁可漏判不可误杀）：按顺序连接符切段，回显段与导航段忽略，
/// 剩下的段必须全是认得出的睡眠写法；任何一段认不出就整体不算纯等待。
/// 认不出的命令照常放行——真命令不能被拦，误杀比漏判代价大得多。
///
/// 导航段（cd / Set-Location）必须与回显同级忽略：命令几乎都以
/// 「cd 工作目录;」开头，不忽略的话 sleep 前面挂个 cd 就绕过守卫了
/// （实拍：cd X; Start-Sleep -Seconds 3; "tick" 被当成真命令放行）
fn pure_wait_secs(command: &str) -> Option<f64> {
    let mut max = 0.0f64;
    let mut saw_sleep = false;
    for segment in split_segments(command) {
        let segment = segment.trim();
        if segment.is_empty() || is_echo_segment(segment) || is_nav_segment(segment) {
            continue;
        }
        let secs = sleep_seconds(segment)?;
        saw_sleep = true;
        max = max.max(secs);
    }
    saw_sleep.then_some(max)
}

/// 按 ; 、&& 、|| 切段（引号内的连接符是文本，不切）
fn split_segments(command: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(open) => {
                current.push(ch);
                // 双引号里反引号转义下一个字符
                if open == '"' && ch == '`' {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    }
                } else if ch == open {
                    // 同引号连写是转义（'' 与 ""）
                    if chars.peek() == Some(&open) {
                        if let Some(escaped) = chars.next() {
                            current.push(escaped);
                        }
                    } else {
                        quote = None;
                    }
                }
            }
            None => {
                if ch == '\'' || ch == '"' {
                    quote = Some(ch);
                    current.push(ch);
                } else if ch == ';' {
                    segments.push(std::mem::take(&mut current));
                } else if (ch == '&' || ch == '|') && chars.peek() == Some(&ch) {
                    chars.next();
                    segments.push(std::mem::take(&mut current));
                } else {
                    current.push(ch);
                }
            }
        }
    }
    segments.push(current);
    segments
}

/// 纯回显段：写出一行字不算干活（等待前后「报平安」就是这么写的）
fn is_echo_segment(segment: &str) -> bool {
    starts_with_command(segment, "write-output")
        || starts_with_command(segment, "echo")
        || starts_with_command(segment, "write-host")
        || is_quoted_string_only(segment)
}

/// 导航段：只切目录、不干活（cd / Set-Location / chdir / pushd）。与回显
/// 同级忽略——否则「cd 之后 sleep」的常见写法整体逃过纯等待判定
fn is_nav_segment(segment: &str) -> bool {
    starts_with_command(segment, "cd")
        || starts_with_command(segment, "set-location")
        || starts_with_command(segment, "chdir")
        || starts_with_command(segment, "pushd")
}

/// 段以给定命令词开头（大小写不敏感；词后必须是空白或结束，避免
/// Write-Outputter 这类前缀相同的误判）
fn starts_with_command(segment: &str, command: &str) -> bool {
    let head: String = segment
        .chars()
        .take(command.len())
        .collect::<String>()
        .to_ascii_lowercase();
    head == command
        && segment
            .chars()
            .nth(command.len())
            .is_none_or(char::is_whitespace)
}

/// 整段只是一个引号字符串（"done"）：直接写字面量是回显，不是命令
fn is_quoted_string_only(segment: &str) -> bool {
    let mut chars = segment.chars().peekable();
    let mut saw_quote = false;
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() || ch == '+' {
            continue;
        }
        if ch != '\'' && ch != '"' {
            return false;
        }
        saw_quote = true;
        // 吃掉到配对引号为止（同引号连写是转义）
        loop {
            match chars.next() {
                None => return false,
                Some(inner) if inner == ch => {
                    if chars.peek() == Some(&ch) {
                        chars.next();
                    } else {
                        break;
                    }
                }
                Some(_) => {}
            }
        }
    }
    saw_quote
}

/// 一段是不是睡眠写法，是则给出秒数。只认这几种：
/// Start-Sleep -Seconds N / -Milliseconds N / -s N / -m N、sleep N、timeout /t N
fn sleep_seconds(segment: &str) -> Option<f64> {
    let mut words = segment.split_whitespace();
    let head = words.next()?.to_ascii_lowercase();
    match head.as_str() {
        "sleep" => parse_seconds(words.next()?),
        "start-sleep" => {
            let flag = words.next()?.to_ascii_lowercase();
            let value = parse_seconds(words.next()?)?;
            match flag.as_str() {
                "-seconds" | "-s" => Some(value),
                "-milliseconds" | "-m" => Some(value / 1000.0),
                _ => None,
            }
        }
        "timeout" => match words.next()?.to_ascii_lowercase().as_str() {
            "/t" => parse_seconds(words.next()?),
            _ => None,
        },
        _ => None,
    }
}

/// 秒数（允许小数：sleep 0.4 这种）；负数与非数字都算认不出
fn parse_seconds(text: &str) -> Option<f64> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

pub(crate) fn register(reg: &crate::agent::tools::registry::ToolRegistry) {
    reg.register_shell(ShellExec);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::Tool;

    /// 命令只有一条工具：前缀与后台都在 shell_exec 上。工具名越少，
    /// 模型选择越少、请求前缀越稳。
    #[test]
    fn shell_tool_family_is_one_name() {
        let names = crate::agent::tools::ToolRegistry::new().all_names();
        assert!(names.iter().any(|name| name == "shell_exec"));
    }

    /// 纯等待识别的判定矩阵：导航段 / 回显段与睡眠同级，任何认不出的
    /// 真命令段都整体放行。cd 前缀曾让「cd X; Start-Sleep N; "tick"」逃过
    /// 守卫（实拍空转），这里钉死
    #[test]
    fn pure_wait_detection_ignores_nav_and_echo() {
        // 导航 + 睡眠 + 裸字符串回显 → 仍是纯等待（cd 不再当护身符）
        assert_eq!(
            pure_wait_secs(r#"cd L:\CCSpace\Wem\wem-rs; Start-Sleep -Seconds 3; "tick""#),
            Some(3.0)
        );
        // Write-Host 回显同样忽略
        assert_eq!(
            pure_wait_secs("Set-Location /tmp; Write-Host ready; sleep 5"),
            Some(5.0)
        );
        // 有真命令段 → 整体不算纯等待（真命令不能被拦）
        assert_eq!(pure_wait_secs("cd /tmp; cargo build; sleep 3"), None);
        // 只有导航，没有睡眠 → 不算纯等待
        assert_eq!(pure_wait_secs("cd /tmp; echo hi"), None);
        // 短等待（低于拒绝阈值）也被识别为纯等待，由调用方按阈值放行
        assert_eq!(pure_wait_secs("sleep 0.4; echo done"), Some(0.4));
    }

    /// 工具面的参数表：跑一条命令所需的一切
    #[test]
    fn schema_covers_the_run_arguments_only() {
        let schema = ShellExec.input_schema();
        let properties = schema.get("properties").expect("有 properties");
        for key in [
            "command",
            "description",
            "timeout_secs",
            "run_in_background",
            "report_every_secs",
            "workdir",
            "pty",
            "pty_inputs",
        ] {
            assert!(
                properties.get(key).is_some(),
                "schema 少了 {key}: {properties}"
            );
        }
        let required = schema.get("required").and_then(|value| value.as_array());
        assert!(
            required.is_none_or(|items| !items.iter().any(|value| value == "command")),
            "command 不该是必填（缺参数要走解析层的可读报错）"
        );
    }

    /// 没给 command：说清楚该怎么调，不要静默。
    #[tokio::test]
    async fn call_without_command_is_explained() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let out = ShellExec.execute(serde_json::json!({}), &ctx).await;
        let text = format!("{out:?}");
        assert!(text.contains("command"), "错误要指明缺的参数: {text}");
    }

    #[tokio::test]
    async fn new_command_requires_description() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let out = ShellExec
            .execute(serde_json::json!({"command": "echo ok"}), &ctx)
            .await;

        assert!(out.is_error(), "{out:?}");
        assert!(
            out.content.contains("必须提供 description"),
            "错误应说明缺失字段: {out:?}"
        );
        assert!(
            ctx.resources
                .tasks
                .list_for_agent(&ctx.ident.agent_id)
                .is_empty(),
            "缺 description 时不得启动任务"
        );
    }

    /// 前台命令在等待期内完成：输出直接作为工具结果返回，不产生后台
    /// 完成通知，也不留下长任务登记行。
    #[tokio::test]
    async fn quick_foreground_command_returns_without_duplicate_notice() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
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
        let tasks = ctx.resources.tasks.list_for_agent(&ctx.ident.agent_id);
        assert!(tasks.is_empty(), "快速前台命令不应留下长任务登记行");
    }

    /// 前台等待期结束后转后台的命令，跑完仍必须发完成通知。
    /// 复现用户实拍：后台任务结束了，模型却一直没收到通知（只能靠轮询）
    #[tokio::test]
    async fn backgrounded_command_notifies_after_waiter_gave_up() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let mut notices = ctx
            .resources
            .tasks
            .take_receiver()
            .await
            .expect("通道未被取走");
        let command = if cfg!(target_os = "windows") {
            "Start-Sleep -Milliseconds 400; Write-Output done"
        } else {
            "sleep 0.4; echo done"
        };

        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": command,
                    "description": "验证转后台后的完成通知",
                    "timeout_secs": 0,
                }),
                &ctx,
            )
            .await;
        assert!(out.content.contains("moved to background task"), "{out:?}");

        let notice = tokio::time::timeout(std::time::Duration::from_secs(15), notices.recv())
            .await
            .expect("转后台后应收到完成通知")
            .expect("通知通道应保持打开");
        assert!(
            notice.text.contains("completed") || notice.text.contains("完成"),
            "通知正文应说明完成: {}",
            notice.text
        );
    }

    /// 超过前台等待期时不杀命令、不重启命令，而是把同一任务转成后台句柄。
    #[tokio::test]
    async fn slow_foreground_command_moves_to_background() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        // 纯 Start-Sleep 会被「纯等待检查」拒掉（那是反面用法），
        // 这里用循环表达「真在跑的长命令」
        let command = if cfg!(target_os = "windows") {
            "1..15 | ForEach-Object { Start-Sleep -Seconds 1 }"
        } else {
            "for i in $(seq 1 15); do sleep 1; done"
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
        let tasks = ctx.resources.tasks.list_for_agent(&ctx.ident.agent_id);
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

    /// 长任务自己报进度：带 report_every_secs 的后台任务在运行期间就把
    /// 「已运行时长 + 输出尾部」送回，模型不必轮询 task_output、也不必设 timer
    #[tokio::test]
    async fn background_task_reports_progress_on_its_own() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let mut notices = ctx
            .resources
            .tasks
            .take_receiver()
            .await
            .expect("通道未被取走");
        // 一条真跑三秒的命令（纯 Start-Sleep 现在会被拒）：每拍吐一行，
        // 进度才有新增输出可报
        let command = if cfg!(target_os = "windows") {
            "1..3 | ForEach-Object { Write-Output \"tick $_\"; Start-Sleep -Seconds 1 }"
        } else {
            "for i in 1 2 3; do echo tick $i; sleep 1; done"
        };

        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": command,
                    "description": "验证周期进度报告",
                    "run_in_background": true,
                    "report_every_secs": 1,
                }),
                &ctx,
            )
            .await;
        assert!(!out.is_error(), "{out:?}");
        assert!(out.content.contains("Background task"), "{out:?}");

        // 等到第一条进度（命令三秒才结束，进度必须自己先到）
        let progress = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                let notice = notices.recv().await.expect("通知通道应保持打开");
                if matches!(
                    notice.source,
                    crate::agent::inbox::InboundSource::TaskProgress { .. }
                ) {
                    return notice;
                }
            }
        })
        .await
        .expect("带 report_every_secs 的后台任务应自己报进度");
        assert!(
            progress.text.contains("已运行"),
            "进度正文应带已运行时长: {}",
            progress.text
        );
        assert!(
            progress.text.contains("tick"),
            "进度正文应带输出尾部: {}",
            progress.text
        );
        assert_eq!(
            progress.target_agent_id, None,
            "主 agent 的任务回给主 agent"
        );

        // 收尾：不必等满三秒
        let stop = ctx
            .resources
            .tasks
            .list_for_agent(&ctx.ident.agent_id)
            .first()
            .and_then(|task| task.stop.clone());
        if let Some(stop) = stop {
            stop.stop().await;
        }
    }

    /// 拿 shell 当定时器用是反面用法（用户实拍：Start-Sleep 130 秒等任务）。
    /// 纯等待命令直接拒绝，并说清正确做法：等任务靠完成通知，定时靠 timer
    #[tokio::test]
    async fn pure_sleep_command_is_rejected() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": "Start-Sleep -Seconds 130; Write-Output waited",
                    "description": "等待后台任务",
                }),
                &ctx,
            )
            .await;

        assert!(out.is_error(), "纯等待应被拒: {out:?}");
        assert!(out.content.contains("不要用 sleep 等任务"), "{out:?}");
        assert!(out.content.contains("timer"), "要指出 timer 工具: {out:?}");
        assert!(
            ctx.resources
                .tasks
                .list_for_agent(&ctx.ident.agent_id)
                .is_empty(),
            "被拒的命令不得启动任务"
        );
    }

    /// 判定只拦「纯等待」：带真实命令的等待放行（宁可漏判不可误杀），
    /// 超时断言不看命令成败，只看没有被当成纯等待拒掉
    #[tokio::test]
    async fn sleep_with_real_work_is_allowed() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": "Start-Sleep -Seconds 2; curl http://localhost:1",
                    "description": "等两秒后探一下端口",
                    "timeout_secs": 2,
                }),
                &ctx,
            )
            .await;
        assert!(
            !out.content.contains("不要用 sleep 等任务"),
            "有真实命令就该放行: {out:?}"
        );

        // 收尾：真跑了的话别留后台进程
        let stop = ctx
            .resources
            .tasks
            .list_for_agent(&ctx.ident.agent_id)
            .first()
            .and_then(|task| task.stop.clone());
        if let Some(stop) = stop {
            stop.stop().await;
        }
    }

    /// 普通命令不受影响（判定放宽，不能误杀）
    #[tokio::test]
    async fn ordinary_command_still_runs() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": "echo hi",
                    "description": "验证普通命令放行",
                }),
                &ctx,
            )
            .await;
        assert!(!out.is_error(), "{out:?}");
        assert!(out.content.contains("hi"), "{out:?}");
    }

    #[test]
    fn self_shutdown_by_image_name_is_refused_but_exact_pid_is_allowed() {
        for command in [
            "Get-Process -Name wem | Stop-Process -Force",
            "Get-Process -Name wem,Wem | Stop-Process -Force",
            "Stop-Process -Name Wem.exe -Force",
            "taskkill /IM wem.exe /F",
            "taskkill /im Wem /t /f",
            "pkill wem",
        ] {
            assert!(kills_wem_by_image_name(command), "{command}");
        }
        for command in [
            "Get-Process -Name wem",
            "Stop-Process -Id 12345 -Force",
            "taskkill /PID 12345 /T /F",
            "Stop-Process -Name notepad -Force",
        ] {
            assert!(!kills_wem_by_image_name(command), "{command}");
        }
    }

    #[tokio::test]
    async fn broad_wem_shutdown_never_launches_a_task() {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": "Get-Process -Name wem,Wem | Stop-Process -Force",
                    "description": "清理 wem 进程",
                }),
                &ctx,
            )
            .await;
        assert!(out.is_error(), "{out:?}");
        assert!(
            out.content.contains("当前 shell 由 Wem daemon 托管"),
            "{out:?}"
        );
        assert!(
            ctx.resources
                .tasks
                .list_for_agent(&ctx.ident.agent_id)
                .is_empty(),
            "被拒的命令不得启动任务"
        );
    }
}
