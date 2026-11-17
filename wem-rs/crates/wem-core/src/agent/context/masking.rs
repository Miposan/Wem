//! 压缩第 1 层：折叠热区外的旧工具结果（不调模型）
//!
//! 依据：SWE-bench 上直接遮蔽工具观察，成本约为一半，解决率与 LLM 摘要相当
//! （The Complexity Trap）。所以顺序是「先做不花模型的减法，压不够再起摘要」。
//!
//! 折叠只发生在派生的 ModelContext 里，账本一个字不动——原文仍在会话历史里，
//! 需要时用 history_search 取回。因此这里既不产生二次生成物，也不丢事实。

use wem_protocol::message::{ContentBlock, Message};

/// 单条结果正文达到这么多字节才值得折叠：太短的结果，一行指路比正文更贵
const MIN_DEMOTE_BYTES: usize = 1_200;

/// 折叠统计（进日志，用于观察第 1 层实际省下多少）
pub(crate) struct MaskStats {
    pub blocks: usize,
    pub bytes: usize,
}

/// 把热区之外的旧工具结果正文换成一行指路。
///
/// 热区从尾部按 token 往回数（与压缩保留尾部同一个量级）；错误结果不折叠——
/// 它是证据，后面可能就靠它定位问题。产物必须是确定的：同一份历史必须折叠出
/// 同一段文字，否则前缀一抖，缓存从破口之后全部重算
pub(crate) fn demote_stale_results(messages: &mut [Message], hot_tokens: u32) -> MaskStats {
    let mut stats = MaskStats {
        blocks: 0,
        bytes: 0,
    };
    let Some(cutoff) = hot_window_start(messages, hot_tokens) else {
        return stats;
    };
    for message in &mut messages[..cutoff] {
        for block in &mut message.content {
            let ContentBlock::ToolResult {
                content,
                is_error,
                artifact,
                ..
            } = block
            else {
                continue;
            };
            if *is_error {
                continue;
            }
            let size: usize = content
                .iter()
                .map(|sub| match sub {
                    ContentBlock::Text { text } => text.len(),
                    _ => 0,
                })
                .sum();
            if size < MIN_DEMOTE_BYTES {
                continue;
            }
            let note = match artifact {
                Some(artifact) => format!(
                    "[工具结果已折叠：{size} 字节。{}；需要时用 history_search 取回原文]",
                    artifact.model_reference()
                ),
                None => format!(
                    "[工具结果已折叠：{size} 字节。原文仍在会话历史里，需要时用 history_search 取回]"
                ),
            };
            *content = vec![ContentBlock::Text { text: note }];
            stats.blocks += 1;
            stats.bytes += size;
        }
    }
    stats
}

/// 热区起点：从尾部往回累计 token，超过 `hot_tokens` 的那条消息之下都算冷区。
/// 整段历史都在热区里时返回 None（什么都不折叠）
fn hot_window_start(messages: &[Message], hot_tokens: u32) -> Option<usize> {
    let mut used = 0u32;
    for index in (0..messages.len()).rev() {
        used += super::usage::estimate_tokens(&messages[index..index + 1]);
        if used > hot_tokens {
            return Some(index);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wem_protocol::message::{MessageKind, MessageSender};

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

    fn assistant_call(id: &str) -> Message {
        Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "file_read".into(),
                input: json!({"path": "a.rs"}),
            }],
        )
    }

    fn text_of(message: &Message) -> String {
        let mut out = String::new();
        for block in &message.content {
            if let ContentBlock::ToolResult { content, .. } = block {
                for sub in content {
                    if let ContentBlock::Text { text } = sub {
                        out.push_str(text);
                    }
                }
            }
        }
        out
    }

    /// 热区之外的大结果被折叠，指路文字带上取回方式
    #[test]
    fn demotes_large_result_outside_hot_window() {
        let mut messages = vec![
            Message::user("读一下 a.rs"),
            assistant_call("t1"),
            tool_result("t1", &"x".repeat(5_000), false),
            Message::user("继续"),
        ];
        let stats = demote_stale_results(&mut messages, 1);

        assert_eq!(stats.blocks, 1);
        let note = text_of(&messages[2]);
        assert!(note.contains("工具结果已折叠"), "{note}");
        assert!(
            note.contains("history_search"),
            "要指明怎么取回原文: {note}"
        );
        // 折叠不改变结构：配对仍然成立
        assert!(matches!(
            messages[2].content[0],
            ContentBlock::ToolResult { .. }
        ));
    }

    /// 热区之内的结果保持原文（连续性是压缩最该保住的东西）
    #[test]
    fn keeps_results_inside_hot_window() {
        let mut messages = vec![
            assistant_call("t1"),
            tool_result("t1", &"x".repeat(5_000), false),
        ];
        let stats = demote_stale_results(&mut messages, 100_000);

        assert_eq!(stats.blocks, 0);
        assert_eq!(text_of(&messages[1]).len(), 5_000);
    }

    /// 错误结果是证据，再旧也不折叠
    #[test]
    fn never_demotes_error_results() {
        let mut messages = vec![
            tool_result("t1", &"error: ".repeat(2_000), true),
            Message::user("继续"),
        ];
        let stats = demote_stale_results(&mut messages, 1);

        assert_eq!(stats.blocks, 0);
        assert!(text_of(&messages[0]).contains("error"));
    }

    /// 确定性的折叠产物：同一份历史两次折叠必须逐字节相同（缓存前提）
    #[test]
    fn folding_is_deterministic() {
        let build = || {
            vec![
                tool_result("t1", &"y".repeat(4_000), false),
                Message::user("继续"),
            ]
        };
        let mut a = build();
        let mut b = build();
        demote_stale_results(&mut a, 1);
        demote_stale_results(&mut b, 1);
        assert_eq!(text_of(&a[0]), text_of(&b[0]));
    }
}
