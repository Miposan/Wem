//! History operations — 检索当前 Agent 的物理对话历史。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::ledger::LedgerMessage;
use crate::agent::tools::{
    HistoryQuery, HistoryRecord, HistorySearchHit, Tool, ToolContext, ToolResult, parse_tool_args,
    schema_for,
};
use wem_agent_core::vocabulary::ContentBlock;

const DEFAULT_LIMIT: usize = 10;
const MAX_LIMIT: usize = 30;
const DEFAULT_CONTEXT: usize = 2;
const MAX_CONTEXT: usize = 3;
const MAX_RECORD_CHARS: usize = 1_600;
const MAX_RESULT_CHARS: usize = 24_000;

pub(crate) struct HistorySearch;

#[derive(Deserialize, JsonSchema)]
struct HistorySearchArgs {
    /// Case-insensitive substring to find in user text, assistant text, thinking,
    /// tool calls, tool results, and artifact references.
    query: String,
    /// Maximum number of matching messages. Defaults to 10, capped at 30.
    #[serde(default)]
    limit: Option<usize>,
    /// Messages shown before and after each match. Defaults to 2, capped at 3.
    #[serde(default)]
    context: Option<usize>,
}

#[async_trait]
impl Tool for HistorySearch {
    fn name(&self) -> &str {
        "history_search"
    }

    fn description(&self) -> &str {
        "Search this agent's persisted conversation history, including messages compacted out of the current context"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<HistorySearchArgs>()
    }

    fn prompt(&self) -> &str {
        "Search persisted conversation history for details that may no longer be in the active context.\n\
         **When to use**: recall an earlier user constraint, a file path, command, error message,\n\
         tool result, decision, or work already attempted after compaction or a long conversation.\n\
         **Tips**:\n\
         - Search distinctive exact substrings: a path, command, function name, error token, or user phrase.\n\
         - Results include physical sequence numbers and neighboring messages; cite those details when continuing work.\n\
         - This searches only the current agent's history. It does not search the filesystem or other sessions."
    }

    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let query = args
            .get("query")
            .and_then(|value| value.as_str())
            .unwrap_or("?");
        if result.is_error() {
            format!("检索历史失败：{query}")
        } else {
            let count = result
                .content
                .lines()
                .filter(|line| line.starts_with("## Hit "))
                .count();
            format!("检索历史 {query}：{count} 条命中")
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args = match parse_tool_args::<HistorySearchArgs>(args) {
            Ok(args) => args,
            Err(error) => return ToolResult::error(error),
        };
        let query = args.query.trim();
        if query.is_empty() {
            return ToolResult::error("query 不能为空");
        }
        let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let context = args.context.unwrap_or(DEFAULT_CONTEXT).min(MAX_CONTEXT);

        let hits = match ctx.resources.history.search(HistoryQuery {
            scope_id: ctx.ident.scope_id.clone(),
            agent_id: ctx.ident.agent_id.clone(),
            query: query.to_string(),
            limit,
            context,
        }) {
            Ok(hits) => hits,
            Err(error) => return ToolResult::error(format!("历史检索失败：{error}")),
        };
        if hits.is_empty() {
            return ToolResult::ok("No historical matches.");
        }

        let mut output = String::new();
        for hit in hits {
            let remaining = MAX_RESULT_CHARS.saturating_sub(output.chars().count());
            let notice = "\n... result truncated; use a narrower query";
            if remaining <= notice.chars().count() {
                break;
            }
            let rendered = render_hit(hit, query);
            if rendered.chars().count() <= remaining {
                output.push_str(&rendered);
            } else {
                let keep = remaining - notice.chars().count();
                output.extend(rendered.chars().take(keep));
                output.push_str(notice);
                break;
            }
        }
        ToolResult::ok(output.trim_end().to_string())
    }
}

fn render_hit(hit: HistorySearchHit, query: &str) -> String {
    let mut output = String::new();
    output.push_str(&format!("## Hit seq {}\n", hit.hit.seq));
    for (offset, record) in hit.before.iter().rev().enumerate() {
        push_record(&mut output, "before", -(offset as i64 + 1), record, query);
    }
    push_record(&mut output, "match", 0, &hit.hit, query);
    for (offset, record) in hit.after.iter().enumerate() {
        push_record(&mut output, "after", offset as i64 + 1, record, query);
    }
    output.push('\n');
    output
}

fn push_record(output: &mut String, label: &str, offset: i64, record: &HistoryRecord, query: &str) {
    let message = &record.message;
    output.push_str(&format!(
        "[{label} {offset:+}] seq={} time={} sender={} kind={}\n",
        record.seq,
        record.created_at_ms,
        message.sender().as_str(),
        message.kind()
    ));
    let mut content = String::new();
    write_message_content(&mut content, message);
    let content = clip_around_match(&content, query, MAX_RECORD_CHARS);
    output.push_str(&content);
    output.push_str("\n\n");
}

fn write_message_content(out: &mut String, message: &LedgerMessage) {
    for block in message.content() {
        match block {
            ContentBlock::Text { text } => {
                out.push_str(text);
                out.push('\n');
            }
            ContentBlock::Thinking { text, .. } => {
                out.push_str("[thinking] ");
                out.push_str(text);
                out.push('\n');
            }
            ContentBlock::ToolUse { name, input, .. } => {
                out.push_str(&format!("[tool_call {name}] {input}\n"));
            }
            ContentBlock::ToolResult {
                content, artifact, ..
            } => {
                out.push_str("[tool_result] ");
                for block in content {
                    if let ContentBlock::Text { text } = block {
                        out.push_str(text);
                    }
                }
                out.push('\n');
                if let Some(artifact) = artifact {
                    out.push_str(&artifact.model_reference());
                    out.push('\n');
                }
            }
            ContentBlock::Image { path } => {
                out.push_str(&format!("[image {path}]\n"));
            }
        }
    }
}

fn clip_around_match(text: &str, query: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.trim_end().to_string();
    }
    let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(query))
        .case_insensitive(true)
        .build()
    else {
        return head_clip(text, max_chars);
    };
    let Some(found) = pattern.find(text) else {
        return head_clip(text, max_chars);
    };

    let total = text.chars().count();
    let match_start = text[..found.start()].chars().count();
    let match_end = text[..found.end()].chars().count();
    let content_budget = max_chars.saturating_sub(2);
    let before_budget = content_budget / 3;
    let mut start = match_start.saturating_sub(before_budget);
    let mut end = (start + content_budget).min(total);
    if match_end > end {
        end = match_end.min(start + content_budget);
        start = end.saturating_sub(content_budget);
    }

    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(text.chars().skip(start).take(end - start));
    if end < total {
        out.push('…');
    }
    out
}

fn head_clip(text: &str, max_chars: usize) -> String {
    let head: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}

pub(crate) fn register(reg: &crate::agent::tools::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::tool_source::ToolSource::builtin("history"),
        std::sync::Arc::new(HistorySearch),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::HistoryQuerySource;
    use std::sync::Arc;

    /// 记下调用自己的会话：检索必须按上下文里的会话路由，不能写死或串到别的会话
    struct FixedHistory {
        scope_id: String,
    }

    impl HistoryQuerySource for FixedHistory {
        fn search(&self, query: HistoryQuery) -> Result<Vec<HistorySearchHit>, String> {
            assert_eq!(query.agent_id, "main");
            assert_eq!(query.scope_id, self.scope_id);
            assert_eq!(query.query, "decision");
            assert_eq!(query.context, 1);
            Ok(vec![HistorySearchHit {
                hit: HistoryRecord {
                    seq: 7,
                    created_at_ms: 1_700_000_000_000,
                    message: LedgerMessage::user("old decision"),
                },
                before: vec![HistoryRecord {
                    seq: 6,
                    created_at_ms: 1_699_999_999_000,
                    message: LedgerMessage::user("earlier"),
                }],
                after: vec![HistoryRecord {
                    seq: 8,
                    created_at_ms: 1_700_000_001_000,
                    message: LedgerMessage::user("later"),
                }],
            }])
        }
    }

    #[tokio::test]
    async fn history_search_returns_sequence_and_context() {
        let (_work_dir, mut ctx) = crate::tests::test_ctx_in_temp_dir();
        let scope_id = ctx.ident.scope_id.clone();
        ctx.resources.history = Arc::new(FixedHistory { scope_id });
        let result = HistorySearch
            .execute(serde_json::json!({"query": "decision", "context": 1}), &ctx)
            .await;

        assert!(!result.is_error(), "{result:?}");
        assert!(result.content.contains("## Hit seq 7"), "{result:?}");
        assert!(result.content.contains("[before -1] seq=6"), "{result:?}");
        assert!(result.content.contains("[match +0] seq=7"), "{result:?}");
        assert!(result.content.contains("[after +1] seq=8"), "{result:?}");
    }

    #[test]
    fn model_cannot_choose_the_agent_scope() {
        let schema = HistorySearch.input_schema();
        let properties = schema["properties"].as_object().unwrap();
        assert!(!properties.contains_key("agent_id"));
        assert!(!properties.contains_key("session_id"));
    }

    #[test]
    fn long_record_keeps_the_matching_text_visible() {
        let text = format!("{} needle {}", "a".repeat(2_000), "b".repeat(2_000));
        let clipped = clip_around_match(&text, "needle", MAX_RECORD_CHARS);

        assert!(clipped.contains("needle"));
        assert!(clipped.chars().count() <= MAX_RECORD_CHARS);
    }
}
