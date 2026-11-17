//! 机械压缩：把热区之前的内容归并成一份折叠清单（不调模型）
//!
//! 依据：SWE-bench 上直接遮蔽工具观察，成本约为一半，解决率与 LLM 摘要相当
//! （The Complexity Trap）。压缩的**范围**由热区决定：热区之前的内容全部进入
//! 压缩，热区边界就是范围边界，不需要另外计算。
//!
//! 产物是一条压缩消息的正文（折叠清单）：哪些工具输出被折叠、各多少字节、
//! 可以怎么取回。原文不动账本、也不动历史，需要时用 history_search 检索。

use std::collections::BTreeMap;

use wem_protocol::message::{ContentBlock, Message, MessageKind};

/// 清单里最多列多少条（再多就只给合计，避免清单本身又变成一大段）
const MAX_LINES: usize = 40;

/// 一次机械压缩的产物
pub(crate) struct FoldPlan {
    /// 压缩消息的正文（折叠清单）
    pub(crate) manifest: String,
    /// 被取代的条数：消息列表前 `replaced` 条进入压缩，之后的是尾部
    pub(crate) replaced: usize,
    /// 折叠掉的正文总字节（日志用）
    pub(crate) folded_bytes: usize,
}

/// 热区起点：从尾部往回累计 token，超过 `hot_tokens` 的位置。
/// 它之前的消息就是这次压缩的范围；整段历史都在热区里时返回 None
pub(crate) fn hot_window_start(messages: &[Message], hot_tokens: u32) -> Option<usize> {
    let mut used = 0u32;
    for index in (0..messages.len()).rev() {
        used += super::usage::estimate_tokens(&messages[index..index + 1]);
        if used > hot_tokens {
            return Some(index);
        }
    }
    None
}

/// 把热区之前的内容归并成清单。
///
/// 范围边界不切开工具调用与其结果：边界落在结果上时向前让位，把整轮一起压掉。
/// 返回 None 表示这一段没有可归并的东西（不值得为它写一条压缩消息）。
pub(crate) fn plan(messages: &[Message], hot_tokens: u32) -> Option<FoldPlan> {
    let mut cutoff = hot_window_start(messages, hot_tokens)?;
    while cutoff < messages.len() && messages[cutoff].kind == MessageKind::ToolResult {
        cutoff += 1;
    }
    if cutoff == 0 {
        return None;
    }

    let calls = call_targets(&messages[..cutoff]);
    let mut lines: Vec<String> = Vec::new();
    let mut folded_bytes = 0usize;
    let mut folded_results = 0usize;
    for message in &messages[..cutoff] {
        for block in &message.content {
            let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } = block
            else {
                continue;
            };
            let target = calls
                .get(tool_use_id)
                .cloned()
                .unwrap_or_else(|| "?".to_string());
            if *is_error {
                // 错误是证据：清单里留一行，别让人以为「出错」这件事被抹掉了
                let head: String = content
                    .iter()
                    .filter_map(|sub| match sub {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>()
                    .chars()
                    .take(120)
                    .collect();
                lines.push(format!("- 错误 {target}：{head}"));
                continue;
            }
            let size: usize = content
                .iter()
                .map(|sub| match sub {
                    ContentBlock::Text { text } => text.len(),
                    _ => 0,
                })
                .sum();
            if size == 0 {
                continue;
            }
            folded_bytes += size;
            folded_results += 1;
            lines.push(format!("- {target}：{size} 字节"));
        }
    }
    // 推理草稿也一并归并：它不是事实（模型下一轮会重新想），通常还比正文长
    let reasoning: usize = messages[..cutoff]
        .iter()
        .map(|message| {
            message
                .content
                .iter()
                .filter(|block| matches!(block, ContentBlock::Thinking { .. }))
                .count()
        })
        .sum();
    if folded_results == 0 && reasoning == 0 && lines.is_empty() {
        return None;
    }

    let mut manifest = String::from(
        "更早的对话已压缩。以下工具输出与推理草稿不再占用上下文，原文仍可用 history_search 检索：\n",
    );
    let listed = lines.len().min(MAX_LINES);
    for line in &lines[..listed] {
        manifest.push_str(line);
        manifest.push('\n');
    }
    if lines.len() > listed {
        manifest.push_str(&format!("- 其余 {} 条略\n", lines.len() - listed));
    }
    manifest.push_str(&format!(
        "合计折叠 {folded_results} 条工具输出（{folded_bytes} 字节）"
    ));
    if reasoning > 0 {
        manifest.push_str(&format!("、{reasoning} 段推理草稿"));
    }
    manifest.push('。');

    Some(FoldPlan {
        manifest,
        replaced: cutoff,
        folded_bytes,
    })
}

/// 工具调用 id → "工具名(目标)"（供清单里指认是哪一次调用）
fn call_targets(messages: &[Message]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for message in messages {
        for block in &message.content {
            let ContentBlock::ToolUse { id, name, input } = block else {
                continue;
            };
            out.insert(id.clone(), format!("{name}({})", input_target(input)));
        }
    }
    out
}

/// 入参里最能指认目标的那一项（路径 / 命令 / 模式），没有就退回整个入参
fn input_target(input: &serde_json::Value) -> String {
    for key in ["path", "command", "pattern", "query", "app_id"] {
        if let Some(value) = input.get(key).and_then(|v| v.as_str()) {
            return value.chars().take(60).collect();
        }
    }
    let whole = serde_json::to_string(input).unwrap_or_default();
    whole.chars().take(60).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wem_protocol::message::MessageSender;

    fn tool_result(id: &str, text: &str, is_error: bool) -> Message {
        Message::from_parts(
            MessageSender::new(MessageSender::TOOL),
            MessageKind::ToolResult,
            vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: vec![ContentBlock::Text {
                    text: text.to_string(),
                }],
                is_error,
                artifact: None,
            }],
        )
    }

    fn read_call(id: &str, path: &str) -> Message {
        Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "file_read".into(),
                input: json!({"path": path}),
            }],
        )
    }

    /// 热区之前的内容归并成一条清单：列出处、字节数、取回方式
    #[test]
    fn plan_lists_folded_tool_results() {
        let messages = vec![
            read_call("t1", "a.rs"),
            tool_result("t1", &"x".repeat(3_000), false),
            Message::user("继续"),
        ];
        // 热区只留最后一条 → 前两条进入压缩
        let plan = plan(&messages, 1).expect("应产出清单");

        assert_eq!(plan.replaced, 2);
        assert!(
            plan.manifest.contains("file_read(a.rs)：3000 字节"),
            "{}",
            plan.manifest
        );
        assert!(
            plan.manifest.contains("history_search"),
            "{}",
            plan.manifest
        );
    }

    /// 错误结果也在清单里留一行：它是证据
    #[test]
    fn plan_keeps_error_hint() {
        let messages = vec![
            read_call("t1", "a.rs"),
            tool_result("t1", "error: boom", true),
            Message::user("继续"),
        ];
        let plan = plan(&messages, 1).expect("应产出清单");
        assert!(plan.manifest.contains("错误"), "{}", plan.manifest);
        assert!(plan.manifest.contains("boom"), "{}", plan.manifest);
    }

    /// 边界落在结果上时向前让位：工具调用与结果整轮一起压
    #[test]
    fn plan_does_not_split_tool_pairs() {
        let messages = vec![
            read_call("t1", "a.rs"),
            tool_result("t1", &"x".repeat(1_000), false),
            Message::user("继续"),
        ];
        let replaced = plan(&messages, 1_500).map(|plan| plan.replaced);
        assert_ne!(replaced, Some(1), "边界不能落在结果上");
    }

    /// 整段历史都在热区里：没有可压的
    #[test]
    fn plan_returns_none_when_everything_is_hot() {
        let messages = vec![Message::user("只有一句")];
        assert!(plan(&messages, 100_000).is_none());
    }
}
