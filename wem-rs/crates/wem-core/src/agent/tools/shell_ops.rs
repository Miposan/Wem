//! Shell tool — 模型面适配层。
//!
//! 这里只负责声明 `shell_exec`、解析模型参数和生成人可读摘要；解释器差异、
//! 权限事实与执行编排在 `agent::shell` 域内处理。

use async_trait::async_trait;

use crate::agent::shell::{self, ShellExecArgs};
use crate::agent::tools::{ShellTool, Tool, ToolContext, ToolResult, schema_for};

pub struct ShellExec;

fn summary_label(args: &serde_json::Value, result: &ToolResult) -> &'static str {
    if result.is_error() {
        "失败"
    } else if args.get("process_id").is_some() {
        "续写进程"
    } else if result.content.starts_with("Started background task")
        || result.content.starts_with("Command is still running")
    {
        "转后台"
    } else {
        "完成"
    }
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
        shell::current_prompt()
    }

    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        if let Some(description) = args
            .get("description")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|description| !description.is_empty())
        {
            return format!("{}：{description}", summary_label(args, result));
        }

        if let Some(process_id) = args.get("process_id").and_then(|value| value.as_u64()) {
            return format!("{}：{process_id}", summary_label(args, result));
        }

        let command = args
            .get("command")
            .and_then(|value| value.as_str())
            .unwrap_or("?");
        let head = command.floor_char_boundary(command.len().min(60));
        format!("运行 {}：{}", summary_label(args, result), &command[..head])
    }

    fn validate_input(&self, args: &serde_json::Value) -> Result<(), String> {
        shell::parse_invocation(args.clone()).map(|_| ())
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let invocation = match shell::parse_invocation(args) {
            Ok(invocation) => invocation,
            Err(error) => return ToolResult::error(error),
        };
        shell::execute_invocation(invocation, ctx).await
    }
}

impl ShellTool for ShellExec {
    fn command_target(&self, args: &serde_json::Value) -> Option<String> {
        shell::command_target(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::Tool;

    /// 命令只有一条工具：exec_command / write_stdin 已并入 shell_exec。
    /// 工具名越少，模型选择越少、请求前缀越稳。
    #[test]
    fn shell_tool_family_is_one_name() {
        let names = crate::agent::tools::AppRegistry::new().all_names();
        assert!(names.iter().any(|name| name == "shell_exec"));
        for gone in ["exec_command", "write_stdin"] {
            assert!(!names.contains(&gone.to_string()), "{gone} 不应单独暴露");
        }
    }

    #[test]
    fn unified_schema_covers_all_three_uses() {
        let schema = ShellExec.input_schema();
        let properties = schema.get("properties").expect("有 properties");
        for key in [
            "command",
            "description",
            "process_id",
            "stdin",
            "timeout_secs",
            "run_in_background",
            "workdir",
        ] {
            assert!(
                properties.get(key).is_some(),
                "schema 少了 {key}: {properties}"
            );
        }
        let required = schema.get("required").and_then(|value| value.as_array());
        assert!(
            required.is_none_or(|items| !items.iter().any(|value| value == "command")),
            "command 不该是必填（续读调用只给 process_id）"
        );
    }

    #[tokio::test]
    async fn mixed_start_and_continue_fields_are_rejected() {
        let ctx = crate::agent::tools::test_support::test_ctx(&std::env::temp_dir());
        let out = ShellExec
            .execute(
                serde_json::json!({
                    "command": "echo hi",
                    "process_id": 1,
                    "description": "run"
                }),
                &ctx,
            )
            .await;

        assert!(out.is_error(), "{out:?}");
        assert_eq!(out.content, "command 与 process_id 只能二选一");
    }

    /// 既没给 command 也没给 process_id：说清楚该怎么调，不要静默。
    #[tokio::test]
    async fn call_without_command_or_process_id_is_explained() {
        let ctx = crate::agent::tools::test_support::test_ctx(&std::env::temp_dir());
        let out = ShellExec.execute(serde_json::json!({}), &ctx).await;
        let text = format!("{out:?}");
        assert!(text.contains("command"), "错误要说清两种用法: {text}");
        assert!(text.contains("process_id"), "{text}");
    }

    #[tokio::test]
    async fn new_command_requires_description() {
        let ctx = crate::agent::tools::test_support::test_ctx(&std::env::temp_dir());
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
        let tasks = ctx.resources.tasks.list_for_agent(&ctx.ident.agent_id);
        assert!(tasks.is_empty(), "快速前台命令不应留下长任务登记行");
    }

    /// 前台等待期结束后转后台的命令，跑完仍必须发完成通知。
    /// 复现用户实拍：后台任务结束了，模型却一直没收到通知（只能靠轮询）
    #[tokio::test]
    async fn backgrounded_command_notifies_after_waiter_gave_up() {
        let ctx = crate::agent::tools::test_support::test_ctx(&std::env::temp_dir());
        let mut notices = ctx.resources.tasks.take_receiver().await.expect("通道未被取走");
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

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn successful_command_reports_success() {
        let mut cmd = shell::build_shell_command("echo ok", &std::env::temp_dir());
        let out = cmd.output().await.expect("应能执行");
        assert!(
            out.status.success(),
            "成功命令不该被判失败: {:?}",
            out.status.code()
        );
    }
}
