//! Shell executor — 前台、后台与交互进程的执行编排。

use crate::agent::tasks::TaskStatus;
use crate::agent::tools::{ToolContext, ToolResult};

use super::{ShellInvocation, current};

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
    match invocation {
        ShellInvocation::Continue { process_id, stdin } => {
            continue_process(process_id, stdin.as_deref(), ctx).await
        }
        ShellInvocation::Start {
            command,
            description,
            workdir,
            timeout_secs,
            run_in_background,
            report_every_secs,
        } => {
            let workdir = resolve_workdir(workdir.as_deref(), ctx);
            // 组装时可能改写命令（PS5 的 && → ;）：说明随结果一起回灌，
            // 否则模型以为短路语义还在
            let note = current().prepare(&command).note;
            if run_in_background {
                let task_id = ctx.resources.background.spawn_with_report(
                    command,
                    Some(description),
                    ctx.ident.agent_id.clone(),
                    &workdir,
                    ctx.env.session_cancel.clone(),
                    report_every_secs.map(std::time::Duration::from_secs),
                );
                return ToolResult::ok(with_note(
                    format!(
                        "Background task {task_id} started. You can end your turn \
                         (a completion notice will wake you when it finishes) or \
                         continue with other work in parallel. No need to poll \
                         task_output — the result arrives on its own."
                    ),
                    note.as_deref(),
                ));
            }

            let mut task = ctx.resources.background.spawn_for_foreground(
                command,
                Some(description),
                ctx.ident.agent_id.clone(),
                &workdir,
                ctx.env.session_cancel.clone(),
            );
            let wait = tokio::time::Duration::from_secs(
                timeout_secs
                    .unwrap_or(DEFAULT_FOREGROUND_WAIT_SECS)
                    .min(MAX_FOREGROUND_WAIT_SECS),
            );
            tokio::select! {
                completion = &mut task.completion => {
                    let Ok(completion) = completion else {
                        return ToolResult::soft_error("Background command watcher stopped");
                    };
                    foreground_completion(completion, note.as_deref())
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
                        return foreground_completion(completion, note.as_deref());
                    }
                    ToolResult::ok(format!(
                        "Still running after {}s; moved to background task {}. \
                         You can end your turn (the completion notice will wake you) \
                         or continue other work in parallel. (task_terminate can \
                         stop it if needed.)",
                        wait.as_secs(),
                        task.task_id,
                    ))
                }
                _ = ctx.env.cancel.cancelled() => {
                    stop_task(ctx, &task.task_id).await;
                    ToolResult::soft_error("Command cancelled")
                }
            }
        }
    }
}

fn foreground_completion(
    completion: crate::agent::exec::background::ForegroundCompletion,
    note: Option<&str>,
) -> ToolResult {
    let successful = matches!(completion.status, TaskStatus::Done { exit: Some(0) });
    let content = with_note(completion.output, note);
    if successful {
        return ToolResult::ok(content);
    }
    match parser_error_advice(&content) {
        // 命令一行都没执行：这算调用错误（计入连续失败保护），不是命令失败
        Some(advice) => ToolResult::error(format!("{content}\n\n{advice}")),
        None => ToolResult::soft_error(content),
    }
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

async fn continue_process(process_id: u64, stdin: Option<&str>, ctx: &ToolContext) -> ToolResult {
    let Some(process) = ctx.resources.exec.get(process_id) else {
        return ToolResult::soft_error(format!("process_id {process_id} 不存在（已结束或被清理）"));
    };
    match process.write_stdin(stdin.unwrap_or("")).await {
        Ok(output) => ToolResult::ok(serde_json::to_string(&output).unwrap_or_default()),
        Err(error) => ToolResult::soft_error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
