//! AskOps — 结构化提问工具（ask_user）
//!
//! 需求有歧义且猜测代价高时，把问题连同选项一次推给用户（复用审批的
//! 挂起/等待机制），答案作为工具结果回给模型——多轮澄清一次调用完成。
//! 只给主 agent（子 agent 卡住走 send_to_main 问主 agent 的既有通道）。
//!
//! 对齐成熟 agent（Claude Code / Codex / DeepSeek harness）的四件事：
//!   - 「其它」自由文本：选项之外用户总能自己输入；客户端自动追加，模型别写
//!   - 多选：逐题 multi_select
//!   - 稳定 id：答案按 id 映射回问题（跳题/部分回答不错位）
//!   - 非阻塞自动解决：auto_resolution_ms 到点用推荐项继续（可被输入打断）

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};
use wem_protocol::wire::agent::event::{
    QuestionOption, QuestionReply, QuestionResolution, UserQuestion,
};

/// auto_resolution_ms 的合法区间（与 Codex 对齐：1-4 分钟）
const AUTO_RESOLUTION_MIN_MS: u64 = 60_000;
const AUTO_RESOLUTION_MAX_MS: u64 = 240_000;

pub(crate) struct AskUser;

#[derive(Deserialize, JsonSchema)]
struct QuestionOptionArg {
    /// Short option label (1-5 words)
    label: String,
    /// One short sentence: impact/tradeoff if chosen
    #[serde(default)]
    description: String,
}

#[derive(Deserialize, JsonSchema)]
struct QuestionArg {
    /// Stable identifier echoed back in the answer (snake_case)
    id: String,
    /// Short header label shown in the UI (12 or fewer chars, e.g. "Scope")
    header: String,
    /// The complete question (single sentence)
    question: String,
    /// Optional supporting text rendered with the question (kept out of option labels)
    #[serde(default)]
    detail: Option<String>,
    /// 2-4 options. Do NOT include an "Other" option — the client adds a free-form one.
    options: Vec<QuestionOptionArg>,
    /// Allow selecting more than one option
    #[serde(default)]
    multi_select: bool,
}

#[derive(Deserialize, JsonSchema)]
struct AskUserArgs {
    /// 1-3 questions to ask
    questions: Vec<QuestionArg>,
    /// Optional auto-resolution window in milliseconds (60000-240000). Include only when the
    /// question is useful but non-blocking and continuing with best judgment is acceptable if
    /// the user does not answer; omit it when explicit input is required before continuing.
    #[serde(default, rename = "autoResolutionMs", alias = "auto_resolution_ms")]
    auto_resolution_ms: Option<u64>,
}

#[async_trait]
impl Tool for AskUser {
    fn name(&self) -> &str {
        "ask_user"
    }

    fn description(&self) -> &str {
        "Ask the user structured question(s) with options; the answers come back as the tool result"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<AskUserArgs>()
    }

    fn prompt(&self) -> &str {
        "Ask the user 1-3 structured questions, each with 2-4 options. The user answers by picking \
         options (and can always type a free-form \"Other\" answer); the chosen answers come back \
         as the result.\n\
         **When to use**: the request is ambiguous and guessing wrong would be costly — rewrites, \
         destructive actions, unclear targets. Do NOT use it for things you can find out by reading \
         the code yourself, and do not use it for trivial confirmations.\n\
         **Tips**:\n\
         - Put the recommended option first and suffix its label with \"(Recommended)\".\n\
         - Give each question a stable snake_case `id` — answers are keyed by it.\n\
         - Keep `header` short (≤12 chars) and questions specific; use `detail` for extra context.\n\
         - Set `multi_select: true` when the choices are not mutually exclusive.\n\
         - Set `autoResolutionMs` (60000-240000) only for non-blocking questions — if the user \
           does not answer in time, the UI picks the recommended option so you can continue.\n\
         - Do NOT add an \"Other\" option yourself — the client adds one automatically.\n\
         - If the user does not answer (timeout or cancellation), the result carries a closing \
           note saying so — then either proceed conservatively or end your turn with the \
           question in your reply."
    }

    fn summary(&self, _args: &serde_json::Value, result: &ToolResult) -> String {
        if result.is_error() {
            "提问失败".into()
        } else {
            "向用户提问".into()
        }
    }

    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool {
        false
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: AskUserArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        // 校验：1-3 问、每问 2-4 选项、id 非空且唯一（错误信息直接教怎么改）
        if args.questions.is_empty() || args.questions.len() > 3 {
            return ToolResult::error("Provide 1-3 questions".to_string());
        }
        let mut seen_ids = std::collections::HashSet::new();
        for (i, q) in args.questions.iter().enumerate() {
            if q.id.trim().is_empty() {
                return ToolResult::error(format!("Question {} needs a non-empty `id`", i + 1));
            }
            if !seen_ids.insert(q.id.clone()) {
                return ToolResult::error(format!("Duplicate question id `{}`", q.id));
            }
            if q.options.len() < 2 || q.options.len() > 4 {
                return ToolResult::error(format!(
                    "Question {} must have 2-4 options (has {})",
                    i + 1,
                    q.options.len()
                ));
            }
        }
        // auto_resolution_ms 落在合法区间（越界钳位，不报错）
        let auto_resolution_ms = args
            .auto_resolution_ms
            .map(|ms| ms.clamp(AUTO_RESOLUTION_MIN_MS, AUTO_RESOLUTION_MAX_MS));

        let questions: Vec<UserQuestion> = args
            .questions
            .into_iter()
            .map(|q| UserQuestion {
                id: q.id,
                header: q.header,
                question: q.question,
                detail: q.detail.filter(|d| !d.trim().is_empty()),
                options: q
                    .options
                    .into_iter()
                    .map(|o| QuestionOption {
                        label: o.label,
                        description: o.description,
                    })
                    .collect(),
                multi_select: q.multi_select,
            })
            .collect();

        let reply = ctx
            .resources
            .ask
            .ask(questions.clone(), auto_resolution_ms)
            .await;
        ToolResult::ok(encode_answers(&questions, &reply))
    }
}

/// 把回执编成给模型看的一行行文本：每题 + 选中项（label 与说明都带上，语义完整）
/// 与「其它」自由文本。按 id 映射；找不到对应答案的题标「未答」。
/// 结尾按结束原因补一句：自动继续与用户放弃都不是「用户选了推荐项」，
/// 不标出来模型会把兜底填的推荐项当成用户的决定
fn encode_answers(questions: &[UserQuestion], reply: &QuestionReply) -> String {
    let mut out = String::from("User answers:\n");
    for q in questions {
        let Some(a) = reply.answers.iter().find(|a| a.id == q.id) else {
            out.push_str(&format!("- {}: (no answer)\n", q.header));
            continue;
        };
        let mut picked: Vec<String> = a
            .selected
            .iter()
            .filter_map(|&i| q.options.get(i))
            .map(|o| {
                if o.description.is_empty() {
                    o.label.clone()
                } else {
                    format!("{}（{}）", o.label, o.description)
                }
            })
            .collect();
        if let Some(custom) = a.custom.as_ref().filter(|c| !c.trim().is_empty()) {
            picked.push(format!("其它：{custom}"));
        }
        if picked.is_empty() {
            out.push_str(&format!("- {}: (no answer)\n", q.header));
        } else {
            out.push_str(&format!("- {}: {}\n", q.header, picked.join("、")));
        }
    }
    // 各题答案照旧保留：放弃也要让模型看见「问过哪几题、都没答」
    match reply.resolution {
        QuestionResolution::Answered => {}
        QuestionResolution::Auto => out.push_str("\n(用户未作答，已按推荐选项自动继续)\n"),
        QuestionResolution::Dismissed => out.push_str("\n(用户放弃了这次提问)\n"),
    }
    out
}

pub(crate) fn register(reg: &crate::agent::tools::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::source_id::SourceId::builtin("interaction"),
        std::sync::Arc::new(AskUser),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::test_support;
    use wem_protocol::wire::agent::event::QuestionAnswer;

    /// 校验：问题数 / 选项数 / id 越界被拒；合法提问走到 sink 并回填答案文案
    #[tokio::test]
    async fn validation_and_answer_roundtrip() {
        struct Fixed(QuestionReply);
        #[async_trait::async_trait]
        impl crate::agent::tools::AskSink for Fixed {
            async fn ask(&self, _q: Vec<UserQuestion>, _auto: Option<u64>) -> QuestionReply {
                self.0.clone()
            }
        }

        let mut ctx = test_support::test_ctx(std::path::Path::new("."));

        // 选项数不足
        let bad = AskUser
            .execute(
                serde_json::json!({"questions": [{"id": "a", "header": "h", "question": "q", "options": [{"label": "only"}]}]}),
                &ctx,
            )
            .await;
        assert!(bad.is_error());
        assert!(bad.content.contains("2-4 options"), "{}", bad.content);

        // 缺 id
        let no_id = AskUser
            .execute(
                serde_json::json!({"questions": [{"header": "h", "question": "q", "options": [{"label": "a"}, {"label": "b"}]}]}),
                &ctx,
            )
            .await;
        assert!(no_id.is_error());
        assert!(no_id.content.contains("id"), "{}", no_id.content);

        // 合法提问 + 有回答（含「其它」自由文本）
        ctx.resources.ask = std::sync::Arc::new(Fixed(QuestionReply {
            answers: vec![QuestionAnswer {
                id: "scope".into(),
                selected: vec![1],
                custom: None,
            }],
            resolution: QuestionResolution::Answered,
        }));
        let ok = AskUser
            .execute(
                serde_json::json!({"questions": [{
                    "id": "scope",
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
        assert!(
            ok.content.contains("Scope: break compat（cleaner）"),
            "{}",
            ok.content
        );

        // 用户放弃
        ctx.resources.ask = std::sync::Arc::new(Fixed(QuestionReply {
            answers: Vec::new(),
            resolution: QuestionResolution::Dismissed,
        }));
        let no_answer = AskUser
            .execute(
                serde_json::json!({"questions": [{
                    "id": "h", "header": "h", "question": "q",
                    "options": [{"label": "a"}, {"label": "b"}]
                }]}),
                &ctx,
            )
            .await;
        assert!(!no_answer.is_error());
        assert!(
            no_answer.content.contains("(用户放弃了这次提问)"),
            "{}",
            no_answer.content
        );
    }

    /// 结束原因进文本：作答不加说明，自动继续 / 放弃各补一句收尾——
    /// 模型不能把「按推荐项自动继续」当成用户选的
    #[test]
    fn encode_answers_marks_resolution() {
        let questions = vec![UserQuestion {
            id: "scope".into(),
            header: "Scope".into(),
            question: "which layer?".into(),
            detail: None,
            options: vec![
                QuestionOption {
                    label: "keep compat".into(),
                    description: String::new(),
                },
                QuestionOption {
                    label: "break compat".into(),
                    description: String::new(),
                },
            ],
            multi_select: false,
        }];
        let answers = vec![QuestionAnswer {
            id: "scope".into(),
            selected: vec![0],
            custom: None,
        }];

        let answered = encode_answers(
            &questions,
            &QuestionReply {
                answers: answers.clone(),
                resolution: QuestionResolution::Answered,
            },
        );
        assert!(answered.contains("Scope: keep compat"), "{answered}");
        assert!(
            !answered.contains("自动继续") && !answered.contains("放弃"),
            "作答不加说明: {answered}"
        );

        let auto = encode_answers(
            &questions,
            &QuestionReply {
                answers,
                resolution: QuestionResolution::Auto,
            },
        );
        assert!(
            auto.contains("(用户未作答，已按推荐选项自动继续)"),
            "{auto}"
        );

        let dismissed = encode_answers(
            &questions,
            &QuestionReply {
                answers: Vec::new(),
                resolution: QuestionResolution::Dismissed,
            },
        );
        assert!(dismissed.contains("(用户放弃了这次提问)"), "{dismissed}");
        assert!(
            dismissed.contains("Scope: (no answer)"),
            "放弃仍保留各题行: {dismissed}"
        );
    }
}
