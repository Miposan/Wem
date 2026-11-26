//! ContextUnit — 压缩使用的工作单元
//!
//! 消息是持久事实的最小单位，但不适合直接作为压缩边界。一个 assistant
//! 工具调用和它的结果必须一起保留或一起折叠，否则 Provider 会收到孤儿
//! tool_use/tool_result。这里把有效消息派生成原子工作单元，压缩只落在单元间。

use wem_protocol::agent::message::{ContentBlock, Message, MessageKind};

#[derive(Debug, Clone, PartialEq, Eq)]
struct ContextUnit {
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// 把消息列表切成不会被折叠拆开的连续单元。
fn segment_messages(messages: &[Message]) -> Vec<ContextUnit> {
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

        units.push(ContextUnit { start, end: index });
    }

    units
}

/// 选择压缩边界：返回 (进入摘要的旧前缀, 保留的热尾部)。
///
/// min_units 是保留的尾部单元数：0 = 全量压缩（空尾合法，手动压缩用）。
pub(crate) fn select_compact_split(
    messages: &[Message],
    min_units: usize,
) -> Option<(&[Message], &[Message])> {
    let units = segment_messages(messages);
    if units.is_empty() {
        return None;
    }

    let retained_units = min_units.min(units.len());
    // 保留 0 个单元 = 明确的全量压缩（空尾合法）；
    // 不提前返回的话 units[len - 0] 会越界
    if retained_units == 0 {
        return Some((messages, &[]));
    }

    if retained_units >= units.len() {
        return None;
    }

    let split_point = units[units.len() - retained_units].start;
    Some((&messages[..split_point], &messages[split_point..]))
}

/// 压缩线：用量越过它就开始压缩（窗口 × 阈值）。唯一定义处——热区由它
/// 相减得到，两处各写一遍公式迟早漂移（浮点截断就已经让 200k 算出 29999）
pub(crate) fn compact_line_tokens(context_budget: u32, compact_threshold: f32) -> u32 {
    (context_budget as f32 * compact_threshold) as u32
}

/// 摘要目标：压完要落到的用量（窗口的一半）。机械压缩只丢过程、正文一条不删，
/// 而正文本身就可能占掉大半个窗口——所以「离压缩线还差一个热区」并不等于
/// 「压够了」，压完仍高于这里就该把正文交给摘要去压。留一半的道理：热区就是
/// 压完剩下的那一段，它还要接着长；压完仍占着半个窗口以上，下一步很快就会
/// 又贴到线上，等于每步压一次、缓存每步失效。
pub(crate) fn summary_target_tokens(context_budget: u32) -> u32 {
    context_budget / 2
}

/// 热区：从历史尾部往回收算的 token 窗口。热区之前的内容是压缩范围，
/// 热区边界就是范围边界——机械摘要与 LLM 摘要共用这份口径。
///
/// 它不是独立参数：压缩线之上的工作空间就是热区，这样「压完剩下的正好是
/// 热区」，两个数说的是同一件事，不给第二个旋钮。夹取只为极端窗口兜底：
/// 小窗口不能让热区细到一屏都装不下，大窗口也不必让「最近不可压」比缓存块大
pub(crate) fn hot_window_tokens(context_budget: u32, compact_threshold: f32) -> u32 {
    context_budget
        .saturating_sub(compact_line_tokens(context_budget, compact_threshold))
        .clamp(8_000, 32_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 保留 0 个单元且无回填目标 = 全量压缩：空尾合法，不许下标越界
    #[test]
    fn compact_split_with_zero_retained_is_full_range() {
        let messages = vec![Message::user("a"), Message::user("b")];
        let (old, tail) = select_compact_split(&messages, 0).expect("全量切分");
        assert_eq!(old.len(), 2);
        assert!(tail.is_empty(), "空尾合法（keep_tail=0 的手动压缩）");
    }

    /// 摘要目标是窗口的一半：机械压缩只丢过程、正文还在，压完仍高于这里就该把
    /// 正文交给摘要，不能停在「离压缩线还差一个热区」就当压够了
    #[test]
    fn summary_target_is_half_the_window() {
        assert_eq!(summary_target_tokens(200_000), 100_000);
        assert_eq!(summary_target_tokens(32_000), 16_000);
    }

    /// 热区由压缩线推导，不给第二个旋钮：阈值 85% → 热区 = 窗口的 15%
    #[test]
    fn hot_window_follows_the_compact_line() {
        assert_eq!(hot_window_tokens(200_000, 0.85), 30_000, "15% of 200k");
        // 夹取只为极端窗口兜底：小窗口不细于一屏、大窗口不粗于缓存块
        assert_eq!(hot_window_tokens(32_000, 0.85), 8_000, "小窗口取 8k 下限");
        assert_eq!(
            hot_window_tokens(4_000_000, 0.85),
            32_000,
            "大窗口取 32k 上限"
        );
    }

    fn assistant_tool_call(id: &str) -> Message {
        Message::from_parts(
            wem_protocol::agent::message::MessageSender::new(
                wem_protocol::agent::message::MessageSender::ASSISTANT,
            ),
            MessageKind::Assistant,
            vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "read_file".into(),
                input: json!({"path": "src/main.rs"}),
            }],
        )
    }

    fn tool_result(id: &str) -> Message {
        Message::from_parts(
            wem_protocol::agent::message::MessageSender::new(
                wem_protocol::agent::message::MessageSender::TOOL,
            ),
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

    /// 切分只落在单元边界上：保留 1 个单元时，尾部从完整的一轮工具调用开始
    #[test]
    fn compact_split_breaks_only_on_unit_boundaries() {
        let messages = vec![
            Message::user("read"),
            assistant_tool_call("a"),
            tool_result("a"),
            Message::user("next"),
            assistant_tool_call("b"),
            tool_result("b"),
        ];

        let (old, tail) = select_compact_split(&messages, 1).unwrap();

        assert_eq!(old.len(), 4);
        assert_eq!(tail.len(), 2, "尾部必须是完整的一轮调用+结果");
        assert_eq!(tail[0].kind, MessageKind::Assistant);
    }

    #[test]
    fn insufficient_units_do_not_compress() {
        let messages = vec![Message::user("one"), Message::user("two")];
        assert!(select_compact_split(&messages, 4).is_none());
    }
}
