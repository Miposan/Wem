//! Shell executor — 前台与后台命令的执行编排。

use crate::agent::shell::current;
use crate::agent::tasks::TaskStatus;
use crate::agent::tools::{ToolContext, ToolResult};

use super::args::ShellInvocation;

/// 前台等待默认 5 秒后自动转后台，避免一条长构建阻塞整个 AgentLoop。
const DEFAULT_FOREGROUND_WAIT_SECS: u64 = 5;
/// 前台等待硬上限：模型显式传 timeout_secs 也只等这么久。工具执行期间
/// AgentLoop 是阻塞的（队列消息只能等下一个 step 边界，用户也看不到进展），
/// 长命令一律转后台——进度靠 task_output 增量读（输出边跑边落盘）
const MAX_FOREGROUND_WAIT_SECS: u64 = 10;

pub(crate) async fn execute_invocation(
    invocation: ShellInvocation,
    ctx: &ToolContext,
) -> ToolResult {
    // 组装时可能改写命令（PS5 的 && → ;）：说明随结果一起回灌，
    // 否则模型以为短路语义还在。两条执行路径用同一份说明
    let ShellInvocation::Start { command, .. } = &invocation;
    let note = current().prepare(command).note;
    if let ShellInvocation::Start { pty: true, .. } = &invocation {
        let request = pty_request(&invocation, ctx);
        let wait = request.wait;
        match super::pty::execute(request, ctx).await {
            Ok(outcome) => return pty_result(outcome, wait, note.as_deref()),
            // 建不起来就退到普通路径，并在结果里明写降级过——不许静默
            Err(super::pty::PtyUnavailable(reason)) => {
                tracing::warn!(reason = %reason, "PTY 建不起来，改走普通路径");
                let result = run_pipes(invocation, ctx, note.as_deref()).await;
                return append_marker(result, "[pty unavailable; ran without]");
            }
        }
    }
    run_pipes(invocation, ctx, note.as_deref()).await
}

/// 前台等待窗口：默认 5s，模型显式给 timeout_secs 也只等这么久（见常量说明）
fn foreground_wait(timeout_secs: Option<u64>) -> tokio::time::Duration {
    tokio::time::Duration::from_secs(
        timeout_secs
            .unwrap_or(DEFAULT_FOREGROUND_WAIT_SECS)
            .min(MAX_FOREGROUND_WAIT_SECS),
    )
}

/// PTY 那次调用的输入事实（结果形状仍归本模块）
fn pty_request(invocation: &ShellInvocation, ctx: &ToolContext) -> super::pty::PtyRequest {
    let ShellInvocation::Start {
        command,
        workdir,
        timeout_secs,
        run_in_background,
        pty_inputs,
        ..
    } = invocation;
    super::pty::PtyRequest {
        command: command.clone(),
        workdir: resolve_workdir(workdir.as_deref(), ctx),
        inputs: pty_inputs.clone(),
        run_in_background: *run_in_background,
        wait: foreground_wait(*timeout_secs),
    }
}

/// PTY 的去向 → 结果。与普通路共用同一套正文与标记（退出码、中断、转后台）
fn pty_result(
    outcome: super::pty::Outcome,
    wait: tokio::time::Duration,
    note: Option<&str>,
) -> ToolResult {
    match outcome {
        super::pty::Outcome::Finished { exit, output } => foreground_completion(
            crate::agent::tasks::background::ForegroundCompletion {
                status: TaskStatus::Done { exit },
                output,
            },
            note,
        ),
        super::pty::Outcome::Failed { reason, output } => {
            ToolResult::soft_error(with_marker(format!("{output}\n\n{reason}"), "[pty failed]"))
        }
        super::pty::Outcome::Started { task_id } => background_started(&task_id, note),
        super::pty::Outcome::StillRunning { task_id } => moved_to_background(&task_id, wait, note),
        super::pty::Outcome::Aborted => aborted(),
    }
}

/// 普通路径：管道 + 后台执行体（PTY 不可用时的回退也是它）
async fn run_pipes(
    invocation: ShellInvocation,
    ctx: &ToolContext,
    note: Option<&str>,
) -> ToolResult {
    // 解析层只交出「跑一条新命令」这一形态，这里只管前台等待与转后台
    let ShellInvocation::Start {
        command,
        description,
        workdir,
        timeout_secs,
        run_in_background,
        report_every_secs,
        ..
    } = invocation;
    let workdir = resolve_workdir(workdir.as_deref(), ctx);
    if run_in_background {
        let task_id = ctx.resources.background.spawn_with_report(
            command,
            Some(description),
            ctx.ident.agent_id.clone(),
            &workdir,
            ctx.env.session_cancel.clone(),
            report_every_secs.map(std::time::Duration::from_secs),
        );
        return background_started(&task_id, note);
    }

    let mut task = ctx.resources.background.spawn_for_foreground(
        command,
        Some(description),
        ctx.ident.agent_id.clone(),
        &workdir,
        ctx.env.session_cancel.clone(),
    );
    let wait = foreground_wait(timeout_secs);
    tokio::select! {
        completion = &mut task.completion => {
            let Ok(completion) = completion else {
                return ToolResult::soft_error("Background command watcher stopped");
            };
            foreground_completion(completion, note)
        }
        _ = tokio::time::sleep(wait) => {
            let completion_already_arrived =
                ctx.resources.background.promote_to_background(&task);
            if completion_already_arrived {
                let Ok(completion) = task.completion.await else {
                    return ToolResult::soft_error(
                        "Background command watcher stopped",
                    );
                };
                return foreground_completion(completion, note);
            }
            moved_to_background(&task.task_id, wait, note)
        }
        _ = ctx.env.cancel.cancelled() => {
            stop_task(ctx, &task.task_id).await;
            aborted()
        }
    }
}

/// 出生即交回任务句柄（两条路径同一句话）
fn background_started(task_id: &str, note: Option<&str>) -> ToolResult {
    ToolResult::ok(with_note(
        format!(
            "Background task {task_id} started. You can end your turn \
             (a completion notice will wake you when it finishes) or \
             continue with other work in parallel. No need to poll \
             task_output — the result arrives on its own."
        ),
        note,
    ))
}

/// 前台等到点、命令还在跑：转后台，结果由完成通知送回（两条路径同一句话）
fn moved_to_background(
    task_id: &str,
    wait: tokio::time::Duration,
    note: Option<&str>,
) -> ToolResult {
    ToolResult::ok(with_note(
        format!(
            "Still running after {}s; moved to background task {task_id}. \
             You can end your turn (the completion notice will wake you) \
             or continue other work in parallel. (task_terminate can \
             stop it if needed.)",
            wait.as_secs(),
        ),
        note,
    ))
}

/// 用户中断：命令被停下，输出可能不完整
fn aborted() -> ToolResult {
    ToolResult::soft_error(with_marker("Command cancelled".to_string(), "[aborted]"))
}

/// 在结果正文末尾追加一行，档位（成功/错误）保持不变
fn append_marker(mut result: ToolResult, marker: &str) -> ToolResult {
    result.content = with_marker(std::mem::take(&mut result.content), marker);
    result
}

/// 前台命令的收尾：正文原样回给模型，结论只在末尾追加一行标记。
///
/// 退出码非零不算「工具失败」——命令跑完了，输出（stdout 与 stderr）一行不丢，
/// 标成结果不好让模型据此换招，但不计入连续失败保护，也不按工具名特判
///（grep 无匹配、diff 有差异都是 1，一律同一个形状）
fn foreground_completion(
    completion: crate::agent::tasks::background::ForegroundCompletion,
    note: Option<&str>,
) -> ToolResult {
    let content = with_note(completion.output, note);
    match completion.status {
        TaskStatus::Done { exit: Some(0) } => ToolResult::ok(content),
        TaskStatus::Done { exit: Some(code) } => {
            let content = with_marker(content, &format!("[exit code {code}]"));
            match parser_error_advice(&content) {
                // 命令一行都没执行：这算调用错误（计入连续失败保护），不是命令失败
                Some(advice) => ToolResult::error(format!("{content}\n\n{advice}")),
                None => ToolResult::soft_error(content),
            }
        }
        // 被信号杀死的情况上游已折成 128+信号号，走到这里的都是真拿不到码
        TaskStatus::Done { exit: None } => {
            ToolResult::soft_error(with_marker(content, "[missing exit status]"))
        }
        TaskStatus::Cancelled => ToolResult::soft_error(with_marker(content, "[aborted]")),
        // 起进程 / 等进程本身出问题：没有退出码可用，正文里已有失败说明
        TaskStatus::Failed(_) | TaskStatus::Running => {
            ToolResult::soft_error(with_marker(content, "[missing exit status]"))
        }
    }
}

/// 正文末尾追加一行标记（退出码 / 缺退出码 / 中断）：输出在前，结论在后。
/// 正文自带结尾换行时不重复补行，空正文直接就是标记
fn with_marker(mut content: String, marker: &str) -> String {
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(marker);
    content
}

/// 把组装时的改写说明挂到结果末尾：模型与界面都要看到「命令被改写过」
fn with_note(mut content: String, note: Option<&str>) -> String {
    if let Some(note) = note {
        content.push_str("\n\n[shell] ");
        content.push_str(note);
    }
    content
}

/// PowerShell 语法错误的识别与修复建议：命中说明命令根本没开始跑。
/// 认两个特征而不是只认 ParserError——正常失败输出里出现这个词（搜日志、
/// 跑解析器测试）不该被当成语法错误
fn parser_error_advice(content: &str) -> Option<&'static str> {
    let parse_error = content.contains("ParserError") && content.contains("At line:");
    parse_error.then_some(
        "命令没有执行：PowerShell 把它当成了语法错误（ParserError）。Windows PowerShell 5 \
         不支持 && 和 ||——改用分号 ; 顺序执行，或把整条命令交给 cmd /c \"...\" 用 cmd 语法跑。",
    )
}

fn resolve_workdir(workdir: Option<&str>, ctx: &ToolContext) -> std::path::PathBuf {
    workdir
        .map(str::trim)
        .filter(|workdir| !workdir.is_empty())
        .map(|workdir| {
            let path = std::path::Path::new(workdir);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                ctx.env.working_dir.join(path)
            }
        })
        .unwrap_or_else(|| ctx.env.working_dir.clone())
}

async fn stop_task(ctx: &ToolContext, task_id: &str) {
    let Some(task) = ctx
        .resources
        .tasks
        .find_for_agent(&ctx.ident.agent_id, task_id)
    else {
        return;
    };
    if let Some(stop) = &task.stop {
        stop.stop().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::Outcome;
    use crate::agent::tools::builtin::shell_exec::tool::ShellExec;
    use crate::agent::tools::builtin::task_output::TaskOutput;
    use crate::agent::tools::layer::interface::Tool;

    /// 非零退出不丢输出：stdout 与 stderr 都在，结论是末尾一行退出码。
    /// 命令跑完了只是结果不好——标成错误给模型看，但不是 Fault（不计入
    /// 连续失败保护）
    #[tokio::test]
    async fn non_zero_exit_keeps_both_streams_and_appends_the_code() {
        // 目录要活到用例结尾：工具按 ctx 的工作目录解析相对路径
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let invocation = super::super::args::parse_invocation(serde_json::json!({
            "command": "Write-Output out-line; [Console]::Error.WriteLine('err-line'); exit 3",
            "description": "exit 3 with stdout and stderr",
        }))
        .expect("参数可解析");

        let result = execute_invocation(invocation, &ctx).await;

        assert!(
            result.content.contains("out-line"),
            "stdout 丢了：{}",
            result.content
        );
        assert!(
            result.content.contains("err-line"),
            "stderr 丢了：{}",
            result.content
        );
        assert!(
            result.content.trim_end().ends_with("[exit code 3]"),
            "末尾应是退出码标记：{}",
            result.content
        );
        assert_eq!(
            result.outcome,
            Outcome::Done { bad: true },
            "非零退出是「结果不好」，不是工具故障"
        );
    }

    /// 找不到命令：正文说 command not found，末尾照实给 127（shell 惯例）。
    /// 命令不存在时说这句的是起进程那一步（见 background 的 spawn_failure）
    #[test]
    fn missing_command_reports_127() {
        let result = foreground_completion(
            crate::agent::tasks::background::ForegroundCompletion {
                status: TaskStatus::Done { exit: Some(127) },
                output: "command not found: nosuchcmd".to_string(),
            },
            None,
        );
        assert!(
            result.content.starts_with("command not found: nosuchcmd"),
            "{}",
            result.content
        );
        assert!(
            result.content.trim_end().ends_with("[exit code 127]"),
            "{}",
            result.content
        );
        assert_eq!(result.outcome, Outcome::Done { bad: true });
    }

    /// 拿不到退出码与用户中断各有自己的标记：输出照样在，结论只有一行
    #[test]
    fn missing_status_and_abort_have_their_own_markers() {
        let missing = foreground_completion(
            crate::agent::tasks::background::ForegroundCompletion {
                status: TaskStatus::Done { exit: None },
                output: "partial\n".to_string(),
            },
            None,
        );
        assert_eq!(missing.content, "partial\n[missing exit status]");

        let aborted = foreground_completion(
            crate::agent::tasks::background::ForegroundCompletion {
                status: TaskStatus::Cancelled,
                output: "Command cancelled".to_string(),
            },
            None,
        );
        assert_eq!(aborted.content, "Command cancelled\n[aborted]");
    }

    // ─── PTY ──────────────────────────────────────────────────

    /// PTY 用例串行跑：强制降级开关是进程级的，真起进程的用例也不该互相挤
    async fn pty_serial() -> tokio::sync::MutexGuard<'static, ()> {
        static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        SERIAL.lock().await
    }

    /// 跑一条命令（可指定 PTY 与预设应答），返回工具结果。
    /// 工作目录是独占临时目录，随函数返回删除——命令已经跑完，结果不受影响
    async fn run_shell(args: serde_json::Value) -> ToolResult {
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let invocation =
            super::super::args::parse_invocation(args).expect("用例给的参数必须能解析");
        execute_invocation(invocation, &ctx).await
    }

    /// PTY 与普通路径唯一可见的差别是「有没有终端」：同一句探针给出相反的答案
    #[tokio::test]
    async fn pty_attaches_a_terminal_and_pipes_do_not() {
        let _serial = pty_serial().await;
        let probe = "if ([Console]::IsOutputRedirected) { 'redirected' } else { 'terminal' }";

        let with_tty = run_shell(serde_json::json!({
            "command": probe,
            "description": "终端探针",
            "pty": true,
        }))
        .await;
        assert!(
            with_tty.content.contains("terminal"),
            "{}",
            with_tty.content
        );

        let without_tty = run_shell(serde_json::json!({
            "command": probe,
            "description": "终端探针",
        }))
        .await;
        assert!(
            without_tty.content.contains("redirected"),
            "{}",
            without_tty.content
        );
    }

    /// 终端流里的颜色码不留在结果里：PTY 路径边读边洗，普通路径在文本视图洗——
    /// 同样的字节走哪条路，进模型的都是纯文本
    #[tokio::test]
    async fn output_has_no_ansi_escapes_on_either_path() {
        let _serial = pty_serial().await;
        let command = "$e = [char]27; Write-Output \"$e[31mred$e[0m plain\"";

        let colored = run_shell(serde_json::json!({
            "command": command,
            "description": "颜色探针",
            "pty": true,
        }))
        .await;
        assert!(colored.content.contains("red"), "{}", colored.content);
        assert!(colored.content.contains("plain"), "{}", colored.content);
        assert!(
            !colored.content.contains('\u{1b}'),
            "转义序列应被洗掉：{}",
            colored.content
        );

        let piped = run_shell(serde_json::json!({
            "command": command,
            "description": "颜色探针",
        }))
        .await;
        assert!(piped.content.contains("red"), "{}", piped.content);
        assert!(
            !piped.content.contains('\u{1b}'),
            "普通路径同样洗掉转义：{}",
            piped.content
        );
    }

    /// 后台命令：进模型的两条路（进度通知、task_output）都不带转义，落盘文件
    /// 保留原始字节——人回看日志要的是原文。颜色码与 OSC 标题设置都要洗掉。
    ///
    /// 每条断言都挂在可观察的事件上而不是时钟上：进度通知以落盘为前提（见
    /// OutputState::progress_if_new），所以等到带末行标记的那条通知，文件里就
    /// 一定有全部三行，读一次即可。不拿完成通知当依据：进程退出后的管道排空
    /// 窗口只有 2 秒，满载时会丢尾巴
    #[tokio::test]
    async fn background_output_is_cleaned_for_the_model_and_kept_raw_on_disk() {
        crate::tests::init_test_data_root();
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let mut notices = ctx
            .resources
            .tasks
            .take_receiver()
            .await
            .expect("通道未被取走");
        let command = if cfg!(target_os = "windows") {
            "$e = [char]27; Write-Output \"$($e)[31mred$($e)[0m\"; \
             Write-Output \"$($e)]0;title$([char]7)\"; Write-Output done; \
             Start-Sleep -Seconds 30"
        } else {
            "printf '\\033[31mred\\033[0m\\n\\033]0;title\\007\\ndone\\n'; sleep 30"
        };
        let invocation = super::super::args::parse_invocation(serde_json::json!({
            "command": command,
            "description": "转义探针",
            "run_in_background": true,
            "report_every_secs": 1,
        }))
        .expect("用例给的参数必须能解析");
        let out = execute_invocation(invocation, &ctx).await;
        assert!(out.content.contains("Background task"), "{out:?}");
        // 出生即登记，本上下文里只有这一条任务
        let task = ctx.resources.tasks.list_for_agent(&ctx.ident.agent_id)[0].clone();

        // 等到带末行标记的进度通知：三行都已落盘（报进度以落盘为前提）。
        // 终态通知先到就是命令没跑成或落盘失败——立刻带着通知原文失败，
        // 别干等到超时
        let mut seen_notices = Vec::new();
        let progress = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            loop {
                let notice = notices.recv().await.expect("通道应保持打开");
                let is_terminal = matches!(
                    notice.source,
                    crate::agent::inbox::InboundSource::Task { .. }
                );
                seen_notices.push(notice.text.clone());
                assert!(
                    !is_terminal,
                    "终态通知先于进度到达（任务状态 {:?}）: {:?}",
                    ctx.resources.tasks.find(&task.id).map(|task| task.status.clone()),
                    seen_notices
                );
                if matches!(
                    notice.source,
                    crate::agent::inbox::InboundSource::TaskProgress { .. }
                ) && notice.text.contains("done")
                {
                    return notice;
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "带 report_every_secs 的后台任务应在输出落盘后报进度（任务状态 {:?}），收到的通知: {:?}",
                ctx.resources.tasks.find(&task.id).map(|task| task.status.clone()),
                seen_notices
            )
        });
        assert!(
            !progress.text.contains('\u{1b}') && !progress.text.contains('\u{7}'),
            "进模型的进度通知不带转义: {:?}",
            progress.text
        );

        // 通知发出即可读到：此刻读文件，原始字节必须都在，不用等
        let raw = task
            .output
            .as_ref()
            .expect("后台命令有输出源")
            .read(None)
            .await
            .unwrap_or_else(|| {
                panic!(
                    "进度已报，文件必有内容（任务状态 {:?}）",
                    ctx.resources
                        .tasks
                        .find(&task.id)
                        .map(|task| task.status.clone())
                )
            });
        assert!(
            raw.contains("\u{1b}[31mred\u{1b}[0m") && raw.contains("\u{1b}]0;title\u{7}"),
            "落盘保留原始字节: {raw:?}"
        );

        // task_output 读同一个文件交给模型：洗过的文本，只剩文字
        let read = TaskOutput::default()
            .execute(serde_json::json!({"task_ids": [task.id]}), &ctx)
            .await;
        assert!(read.content.contains("red"), "{}", read.content);
        assert!(
            !read.content.contains('\u{1b}') && !read.content.contains('\u{7}'),
            "task_output 进模型不带转义: {:?}",
            read.content
        );

        // 收尾：不必等 sleep 跑完
        if let Some(stop) = &task.stop {
            stop.stop().await;
        }
    }

    /// 后台 PTY 的终态跟子进程退出走，不跟读端 EOF 走。平台可能晚发
    /// EOF；旧实现会因此让任务永久停在 Running，并拖住 daemon 退休。
    #[tokio::test]
    async fn backgrounded_pty_settles_when_process_exits() {
        let _serial = pty_serial().await;
        let (_dir, ctx) = crate::tests::test_ctx_in_temp_dir();
        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": "Write-Output done",
                    "description": "后台 PTY 收尾探针",
                    "pty": true,
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await;
        assert!(!out.is_error(), "{out:?}");

        let task = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(task) = ctx
                    .resources
                    .tasks
                    .list_for_agent(&ctx.ident.agent_id)
                    .into_iter()
                    .find(|task| task.status.is_terminal())
                {
                    return task;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("PTY 进程退出后任务必须有终态");
        assert!(
            matches!(task.status, TaskStatus::Done { .. }),
            "{:?}",
            task.status
        );
    }

    /// 预设应答：命令读一行输入，pty_inputs 里的那条被送进去（自动补回车）
    #[tokio::test]
    async fn pty_inputs_answer_a_prompt() {
        let _serial = pty_serial().await;
        let result = run_shell(serde_json::json!({
            "command": "$line = Read-Host 'answer'; Write-Output \"got:$line\"",
            "description": "读一行输入",
            "pty": true,
            "pty_inputs": ["yes"],
        }))
        .await;
        assert!(result.content.contains("got:yes"), "{}", result.content);
    }

    /// 建不起来就回退普通路径，并在结果里明写降级过——命令照跑，模型看得见
    /// 「这次没有终端」
    #[tokio::test]
    async fn pty_failure_falls_back_and_says_so() {
        let _serial = pty_serial().await;
        super::super::pty::force_unavailable(true);
        let result = run_shell(serde_json::json!({
            "command": "Write-Output ran",
            "description": "降级探针",
            "pty": true,
        }))
        .await;
        super::super::pty::force_unavailable(false);

        assert!(
            result.content.contains("ran"),
            "命令照跑：{}",
            result.content
        );
        assert!(
            result.content.contains("[pty unavailable; ran without]"),
            "降级必须写明：{}",
            result.content
        );
    }

    /// PowerShell 的语法错误单独归类：命令根本没跑，结果要直接给
    /// 「改用 cmd /c 或分号」的修复建议
    #[test]
    fn parser_error_is_classified_apart_with_a_fix() {
        let output = "At line:1 char:8\n+ git commit && git push\n+          ~~\n\
                      The token '&&' is not a valid statement separator in this version.\n\
                      CategoryInfo : ParserError: (:) [], ParentContainsErrorRecordException";
        let advice = parser_error_advice(output).expect("应识别为语法错误");
        assert!(advice.contains("cmd /c"), "{advice}");
        assert!(advice.contains(';'), "{advice}");
    }

    /// 普通失败不能被误判：只出现 ParserError 字样（没有 PowerShell 错误帧）
    /// 时按普通失败处理
    #[test]
    fn ordinary_failures_are_not_parser_errors() {
        assert_eq!(parser_error_advice("error[E0308]: mismatched types"), None);
        assert_eq!(
            parser_error_advice("assertion failed: expected the ParserError variant"),
            None
        );
    }

    /// 改写说明挂在结果末尾：跑成功的命令也要说清自己失去了短路语义
    #[test]
    fn rewrite_note_is_appended_to_the_result() {
        assert_eq!(
            with_note("ok".into(), Some("已改写为 ';'")),
            "ok\n\n[shell] 已改写为 ';'"
        );
        assert_eq!(with_note("ok".into(), None), "ok");
    }
}
