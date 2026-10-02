//! AskOps — 结构化提问工具（ask_user）
//!
//! 需求有歧义且猜测代价高时，把问题连同选项一次推给用户（复用审批的
//! 挂起/等待机制），答案作为工具结果回给模型——多轮澄清一次调用完成。
//! 只给主 agent（子 agent 卡住走 send_to_agent 问主 agent 的既有通道）。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolContext, ToolResult, schema_for, parse_tool_args};
use wem_protocol::event::{QuestionOption, UserQuestion};

pub struct AskUser;

#[derive(Deserialize, JsonSchema)]
struct QuestionOptionArg {
    /// Short option label (1-4 words)
    label: String,
    /// What this option means (one line)
    #[serde(default)]
    description: String,
}

#[derive(Deserialize, JsonSchema)]
struct QuestionArg {
    /// Short header for the question (one or two words, e.g. "Scope")
    header: String,
    /// The full question to ask
    question: String,
    /// 2-4 mutually exclusive options
    options: Vec<QuestionOptionArg>,
}

#[derive(Deserialize, JsonSchema)]
struct AskUserArgs {
    /// 1-3 questions to ask (each with options)
    questions: Vec<QuestionArg>,
}

#[async_trait]
impl Tool for AskUser {
    fn name(&self) -> &str { "ask_user" }

    fn description(&self) -> &str {
        "Ask the user a structured question with options; the answer comes back as the tool result"
    }

    fn input_schema(&self) -> serde_json::Value { schema_for::<AskUserArgs>() }

    fn prompt(&self) -> &str {
        "Ask the user 1-3 structured questions, each with 2-4 mutually exclusive options. \
         The user answers by picking options in the UI; the picked labels come back as the result.\n\
         **When to use**: the request is ambiguous and guessing wrong would be costly — rewrites, \
         destructive actions, unclear targets. Do NOT use it for things you can find out by reading \
         the code yourself, and do not use it for trivial confirmations.\n\
         **Tips**:\n\
         - Put the recommended option first and say so in its description.\n\
         - Keep headers short and questions specific.\n\
         - If the user does not answer (timeout or cancellation), you get \"no answer\" back — \
           then either proceed conservatively or end your turn with the question in your reply."
    }

    fn summary(&self, _args: &serde_json::Value, result: &ToolResult) -> String {
        if result.is_error() { "提问失败".into() } else { "向用户提问".into() }
    }

    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool { false }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: AskUserArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        // 校验：1-3 问、每问 2-4 选项（错误信息直接教怎么改）
        if args.questions.is_empty() || args.questions.len() > 3 {
            return ToolResult::error("Provide 1-3 questions".to_string());
        }
        for (i, q) in args.questions.iter().enumerate() {
            if q.options.len() < 2 || q.options.len() > 4 {
                return ToolResult::error(format!(
                    "Question {} must have 2-4 options (has {})",
                    i + 1,
                    q.options.len()
                ));
            }
        }

        let questions: Vec<UserQuestion> = args
            .questions
            .into_iter()
            .map(|q| UserQuestion {
                header: q.header,
                question: q.question,
                options: q
                    .options
                    .into_iter()
                    .map(|o| QuestionOption { label: o.label, description: o.description })
                    .collect(),
            })
            .collect();

        match ctx.resources.ask.ask(questions.clone()).await {
            Some(picks) => {
                // 回给模型：每题 + 选中项（label 与说明都带上，语义完整）
                let mut out = String::from("User answers:\n");
                for (q, &pick) in questions.iter().zip(picks.iter()) {
                    let Some(opt) = q.options.get(pick) else { continue };
                    out.push_str(&format!("- {}: {}", q.header, opt.label));
                    if !opt.description.is_empty() {
                        out.push_str(&format!("（{}）", opt.description));
                    }
                    out.push('\n');
                }
                ToolResult::ok(out)
            }
            None => ToolResult::ok(
                "No answer (the user did not respond). Proceed as you see fit or finish your \
                 turn with the question in your reply.",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::test_support;

    /// 校验：问题数与选项数越界被拒；合法提问走到 sink 并回填答案文案
    #[tokio::test]
    async fn validation_and_answer_roundtrip() {
        struct Fixed(Option<Vec<usize>>);
        #[async_trait::async_trait]
        impl crate::agent::tools::AskSink for Fixed {
            async fn ask(&self, _q: Vec<UserQuestion>) -> Option<Vec<usize>> {
                self.0.clone()
            }
        }

        let mut ctx = test_support::test_ctx(std::path::Path::new("."), None);

        // 选项数不足
        let bad = AskUser
            .execute(
                serde_json::json!({"questions": [{"header": "h", "question": "q", "options": [{"label": "only"}]}]}),
                &ctx,
            )
            .await;
        assert!(bad.is_error());
        assert!(bad.content.contains("2-4 options"), "{}", bad.content);

        // 合法提问 + 有回答
        ctx.resources.ask = std::sync::Arc::new(Fixed(Some(vec![1])));
        let ok = AskUser
            .execute(
                serde_json::json!({"questions": [{
                    "header": "Scope",
                    "question": "which layer?",
                    "options": [
                        {"label": "keep compat", "description": "safer"},
                        {"label": "break compat", "description": "cleaner"}
                    ]
                }]}),
                &ctx,
            )
            .await;
        assert!(!ok.is_error(), "{}", ok.content);
        assert!(ok.content.contains("Scope: break compat"), "{}", ok.content);

        // 未回答
        ctx.resources.ask = std::sync::Arc::new(Fixed(None));
        let no_answer = AskUser
            .execute(
                serde_json::json!({"questions": [{
                    "header": "h", "question": "q",
                    "options": [{"label": "a"}, {"label": "b"}]
                }]}),
                &ctx,
            )
            .await;
        assert!(!no_answer.is_error());
        assert!(no_answer.content.contains("No answer"), "{}", no_answer.content);
    }
}
