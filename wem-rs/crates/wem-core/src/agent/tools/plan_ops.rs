//! PlanOps — 计划工具（update_plan）
//!
//! 模型对自己工作的管理：全量提交计划（replace 语义），用户侧渲染为
//! 步骤进度（第 3 步 / 共 7 步）。与 task_* 控制面分工明确：这里回答
//! 「我打算做什么」，task_* 回答「系统里跑着什么」——两者不合并。
//!
//! 状态落地经 ToolResources.plan 闭包（runtime 层注入：会话事实 + UI 广播），
//! 工具域不碰 SessionEvent。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolContext, ToolResult, schema_for, parse_tool_args};
use wem_protocol::event::PlanStep;

pub struct UpdatePlan;

#[derive(Deserialize, JsonSchema)]
struct PlanStepArg {
    /// Short description of this step (one line)
    step: String,
    /// One of: pending | in_progress | completed
    status: String,
}

#[derive(Deserialize, JsonSchema)]
struct UpdatePlanArgs {
    /// The full plan — replaces the previous one (keep it short, 3-8 steps)
    plan: Vec<PlanStepArg>,
}

#[async_trait]
impl Tool for UpdatePlan {
    fn name(&self) -> &str { "update_plan" }

    fn description(&self) -> &str {
        "Submit or update the task plan (full replacement); the user sees it as a progress bar"
    }

    fn input_schema(&self) -> serde_json::Value { schema_for::<UpdatePlanArgs>() }

    fn prompt(&self) -> &str {
        "Submit the full task plan and update it as you make progress. The user sees it \
         as a step-by-step progress bar.\n\
         **When to use**: multi-step tasks — lay out the plan up front, then update statuses \
         as steps complete. Skip it for trivial single-step tasks.\n\
         **Tips**:\n\
         - Each call replaces the previous plan — always send the complete list.\n\
         - status must be one of: pending, in_progress, completed. At most ONE step may be in_progress.\n\
         - Keep steps short (one line each); 3-8 steps is a good size.\n\
         - This is your own work plan. Do not confuse it with task_list (that one tracks \
           background commands, processes and sub-agents)."
    }

    fn summary(&self, _args: &serde_json::Value, result: &ToolResult) -> String {
        if result.is_error() { "更新计划失败".into() } else { "更新计划".into() }
    }

    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: UpdatePlanArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        if args.plan.is_empty() {
            return ToolResult::error("Plan is empty — provide at least one step".to_string());
        }
        // 校验：status 合法 + 至多一个 in_progress（模型的常见错误，错误信息直接教怎么改）
        let mut in_progress = 0usize;
        for (i, s) in args.plan.iter().enumerate() {
            match s.status.as_str() {
                "pending" | "completed" => {}
                "in_progress" => in_progress += 1,
                other => {
                    return ToolResult::error(format!(
                        "Invalid status '{}' at step {}: use pending, in_progress, or completed",
                        other, i + 1
                    ));
                }
            }
        }
        if in_progress > 1 {
            return ToolResult::error("At most one step may be in_progress".to_string());
        }

        // 出口：runtime 层注入的闭包（落会话事实 + 广播 UI 事件）
        let plan: Vec<PlanStep> = args
            .plan
            .into_iter()
            .map(|s| PlanStep { step: s.step, status: s.status })
            .collect();
        (ctx.resources.plan)(plan.clone());

        // 回给模型的确认带当前进度，便于它对齐自己的叙述
        let total = plan.len();
        let done = plan.iter().filter(|s| s.status == "completed").count();
        let progress = match plan.iter().position(|s| s.status == "in_progress") {
            Some(i) => format!("step {} of {} in progress, {} done", i + 1, total, done),
            None => format!("{} of {} done", done, total),
        };
        ToolResult::ok(format!("Plan updated ({progress})."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::test_support;

    fn ctx_with_sink(sink: std::sync::Arc<std::sync::Mutex<Vec<Vec<PlanStep>>>>) -> ToolContext {
        let mut ctx = test_support::test_ctx(std::path::Path::new("."), None);
        ctx.resources.plan = std::sync::Arc::new(move |plan: Vec<PlanStep>| {
            sink.lock().expect("测试收集器锁").push(plan);
        });
        ctx
    }

    /// 校验：合法计划通过并落进出口；多 in_progress / 非法 status 被拒
    #[tokio::test]
    async fn plan_validation_and_sink() {
        let sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ctx = ctx_with_sink(sink.clone());

        let ok = UpdatePlan
            .execute(
                serde_json::json!({"plan": [
                    {"step": "read code", "status": "completed"},
                    {"step": "patch it", "status": "in_progress"},
                    {"step": "verify", "status": "pending"}
                ]}),
                &ctx,
            )
            .await;
        assert!(!ok.is_error(), "{}", ok.content);
        assert!(ok.content.contains("step 2 of 3"), "{}", ok.content);
        assert_eq!(sink.lock().unwrap().len(), 1, "出口被调用一次");

        let two_active = UpdatePlan
            .execute(
                serde_json::json!({"plan": [
                    {"step": "a", "status": "in_progress"},
                    {"step": "b", "status": "in_progress"}
                ]}),
                &ctx,
            )
            .await;
        assert!(two_active.is_error());
        assert!(two_active.content.contains("At most one"));

        let bad_status = UpdatePlan
            .execute(
                serde_json::json!({"plan": [{"step": "a", "status": "doing"}]}),
                &ctx,
            )
            .await;
        assert!(bad_status.is_error());
        assert!(bad_status.content.contains("Invalid status"));
    }
}
