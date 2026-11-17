//! ContextUnit — 压缩使用的工作单元
//!
//! 消息是持久事实的最小单位，但不适合直接作为压缩边界。一个 assistant
//! 工具调用和它的结果必须一起保留或一起折叠，否则 Provider 会收到孤儿
//! tool_use/tool_result。这里把有效消息派生成原子工作单元，压缩只落在单元间。

use wem_protocol::message::{ContentBlock, Message, MessageKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContextUnit {
    pub start: usize,
    pub end: usize,
    pub estimated_tokens: u32,
}

/// 把消息列表切成不会被折叠拆开的连续单元。
pub(crate) fn segment_messages(messages: &[Message]) -> Vec<ContextUnit> {
    let mut units = Vec::new();
    let mut index = 0;

    while index < messages.len() {
        let start = index;
        // 工具调用与其结果必须同进同出：以「带 ToolUse 的 assistant 消息」
        // 起头时，把紧随其后的工具结果一起吞进本单元
        let is_tool_batch = messages[index].kind == MessageKind::Assistant
            && messages[index]
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
        index += 1;

        if is_tool_batch {
            while index < messages.len()
                && messages[index].kind == MessageKind::ToolResult
                && messages[index]
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
            {
                index += 1;
            }
        }

        units.push(ContextUnit {
            start,
            end: index,
            estimated_tokens: super::usage::estimate_tokens(&messages[start..index]),
        });
    }

    units
}

/// 选择压缩边界：返回 (进入摘要的旧前缀, 保留的热尾部)。
pub(crate) fn select_compact_split(
    messages: &[Message],
    min_units: usize,
    tail_token_target: u32,
) -> Option<(&[Message], &[Message])> {
    let units = segment_messages(messages);
    if units.is_empty() {
        return None;
    }

    let mut retained_units = min_units.min(units.len());
    // 保留 0 个单元且没有回填目标 = 明确的全量压缩（空尾合法）；
    // 不提前返回的话 units[len - 0] 会越界
    if retained_units == 0 && tail_token_target == 0 {
        return Some((&messages[..], &messages[messages.len()..]));
    }
    let mut retained_tokens = units[units.len() - retained_units..]
        .iter()
        .map(|unit| unit.estimated_tokens)
        .sum::<u32>();

    while retained_units < units.len() && retained_tokens < tail_token_target {
        retained_units += 1;
        retained_tokens += units[units.len() - retained_units].estimated_tokens;
    }

    if retained_units >= units.len() {
        return None;
    }

    let split_point = units[units.len() - retained_units].start;
    Some((&messages[..split_point], &messages[split_point..]))
}

pub(crate) fn tail_token_target(context_budget: u32) -> u32 {
    ((context_budget as f32 * 0.15) as u32).clamp(8_000, 32_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 保留 0 个单元且无回填目标 = 全量压缩：空尾合法，不许下标越界
    #[test]
    fn compact_split_with_zero_retained_is_full_range() {
        let messages = vec![Message::user("a"), Message::user("b")];
        let (old, tail) = select_compact_split(&messages, 0, 0).expect("全量切分");
        assert_eq!(old.len(), 2);
        assert!(tail.is_empty(), "空尾合法（keep_tail=0 的手动压缩）");
    }

    fn assistant_tool_call(id: &str) -> Message {
        Message::from_parts(
            wem_protocol::message::MessageSender::new(
                wem_protocol::message::MessageSender::ASSISTANT,
            ),
            MessageKind::Assistant,
            vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "file_read".into(),
                input: json!({"path": "src/main.rs"}),
            }],
        )
    }

    fn tool_result(id: &str) -> Message {
        Message::from_parts(
            wem_protocol::message::MessageSender::new(wem_protocol::message::MessageSender::TOOL),
            MessageKind::ToolResult,
            vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: vec![ContentBlock::Text { text: "ok".into() }],
                is_error: false,
                artifact: None,
            }],
        )
    }

    #[test]
    fn tool_call_and_results_form_one_atomic_unit() {
        let messages = vec![
            Message::user("read"),
            assistant_tool_call("a"),
            tool_result("a"),
            Message::user("next"),
        ];
        let units = segment_messages(&messages);

        assert_eq!(units.len(), 3);
        assert_eq!(units[1].start, 1);
        assert_eq!(units[1].end, 3);
    }

    #[test]
    fn compact_split_keeps_complete_units_and_token_target() {
        let messages: Vec<_> = (0..8)
            .map(|i| Message::user(format!("{i} {}", "x".repeat(1_000))))
            .collect();

        let (old, tail) = select_compact_split(&messages, 4, 1_500).unwrap();

        assert_eq!(old.len(), 2);
        assert_eq!(tail.len(), 6);
    }

    #[test]
    fn insufficient_units_do_not_compress() {
        let messages = vec![Message::user("one"), Message::user("two")];
        assert!(select_compact_split(&messages, 4, 8_000).is_none());
    }
}
