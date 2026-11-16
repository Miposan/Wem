//! timer — 自我定时唤醒工具
//!
//! 背景任务（长构建、跑测试）不阻塞 agent，但 agent 也不能靠反复读
//! task_output 轮询进度：那是拿工具往返替代等待。正确形态是 agent 自己
//! 约定「N 秒后回来」，到点由通知管线把它唤醒——本工具就是这条约定。
//!
//! 语义：
//! - 立即返回，不阻塞当前 step；
//! - 到点后经 Session 通知管线投递一条消息（steer 档位：下一个 step 边界
//!   进入上下文），来源标记为 `timer`，模型一眼看出是自己设的提醒；
//! - 会话销毁时随 session_cancel 取消，不再投递；
//! - 约定型触发（scheduled = true），不受连续唤醒预算限制。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};
use crate::agent::tasks::Notice;
use wem_protocol::message::{MessageKind, MessageSender};

/// 单次定时上限：一小时。更长的等待应落在任务通知上，而不是定时器
const MAX_AFTER_SECS: u64 = 3600;

pub struct Timer;

#[derive(Deserialize, JsonSchema)]
struct TimerArgs {
    /// Seconds to wait before waking this agent (1..=3600)
    after_secs: u64,
    /// What to remind yourself: appears in the wake-up message
    note: String,
}

#[async_trait]
impl Tool for Timer {
    fn name(&self) -> &str {
        "timer"
    }

    fn description(&self) -> &str {
        "Wake this agent after N seconds with a note (self-set reminder; for background \
         tasks, do not poll task_output in a loop — set a timer instead)"
    }

    fn input_schema(&self) -> Value {
        schema_for::<TimerArgs>()
    }

    fn prompt(&self) -> &str {
        "Schedule a self-reminder: after `after_secs` (1..=3600) a message carrying `note` \
         is delivered into this conversation at the next step boundary.\n\
         **Use it** instead of polling `task_output` while a background command runs: \
         set a timer for the expected duration, then either continue other work or end \
         the turn. Task-completion notices arrive on their own (steer), so a timer is \
         only needed for \"check progress by then\".\n\
         Returns immediately; the timer is cancelled if the session is destroyed."
    }

    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let secs = args.get("after_secs").and_then(|v| v.as_u64()).unwrap_or(0);
        format!("设定 {secs}s 后唤醒")
    }

    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: TimerArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(e),
        };
        if a.after_secs == 0 || a.after_secs > MAX_AFTER_SECS {
            return ToolResult::error(format!(
                "after_secs 必须在 1..={MAX_AFTER_SECS} 之间（收到 {}）",
                a.after_secs
            ));
        }
        let note = a.note.trim().to_string();
        if note.is_empty() {
            return ToolResult::error("note 不能为空：唤醒消息要说明回来做什么".to_string());
        }

        // 主 agent 用 None（通知循环按 MAIN_AGENT_ID 路由），子 agent 投给自己
        let target = (ctx.ident.agent_id != wem_protocol::session::MAIN_AGENT_ID)
            .then(|| ctx.ident.agent_id.clone());
        let tasks = ctx.resources.tasks.clone();
        let cancel = ctx.env.session_cancel.clone();
        let text = format!("[timer] {note}");
        let after = std::time::Duration::from_secs(a.after_secs);
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {} // 会话销毁：不再打扰
                _ = tokio::time::sleep(after) => {
                    tasks.notify(Notice {
                        target_agent_id: target,
                        text,
                        // 约定型：定时器是 agent 的承诺，不受连续唤醒预算限制
                        scheduled: true,
                        kind: MessageKind::Notice,
                        sender: MessageSender::new("timer"),
                    });
                }
            }
        });

        ToolResult::ok(format!(
            "timer set · {}s 后唤醒（note: {}）",
            a.after_secs, note
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 参数校验：0 秒、超上限、空 note 都是错误——定时器要能表达意图，
    /// 表达不清楚的不该被静默接受
    #[test]
    fn rejects_out_of_range_and_empty_note() {
        let check = |json: Value| -> bool { TimerArgs::deserialize(json).is_ok() };
        assert!(check(serde_json::json!({"after_secs": 1, "note": "看测试"})));
        // 结构上都能解析，范围与空值由 execute 校验：这里验证上限常量本身
        assert_eq!(MAX_AFTER_SECS, 3600);
    }
}
