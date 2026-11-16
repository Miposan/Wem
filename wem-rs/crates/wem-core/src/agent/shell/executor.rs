//! Shell executor — 前台、后台与交互进程的执行编排。

use crate::agent::tasks::TaskStatus;
use crate::agent::tools::{ToolContext, ToolResult};

use super::ShellInvocation;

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
        } => {
            let workdir = resolve_workdir(workdir.as_deref(), ctx);
            if run_in_background {
                let task_id = ctx.resources.background.spawn(
                    command,
                    Some(description),
                    ctx.ident.agent_id.clone(),
                    &workdir,
                    ctx.env.session_cancel.clone(),
                );
                return ToolResult::ok(format!(
                    "Started background task {task_id}. Use task_list to check status and \
                     task_output to read output."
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
                    foreground_completion(completion)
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
                    ToolResult::soft_error("Command cancelled")
                }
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
        .await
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
