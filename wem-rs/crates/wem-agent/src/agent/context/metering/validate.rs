//! 验证 — 组装出口的产物质检
//!
//! 发给 LLM 前的最后一道关：无论历史如何（中断产生的孤儿 tool_use、历史
//! 遗留、未来 hook/记忆注入的副作用），输出给 provider 的 messages 必须
//! 合法。与「组装（assembly）/ 压缩（compaction）/ 计量（usage）」并列的一等职责。
//!
//! 作用于组装候选消息：预算约束只动 ToolResult 来源；随后修复
//! tool_use↔tool_result 配对，并删除修复后变空的消息。模型请求和
//! fork 上下文转交分别复用这两个清洗阶段。

use wem_protocol::agent::message::{ContentBlock, Message, MessageKind};

/// Tool result 截断阈值（**字节**）：随上下文预算分档（预算大小的派生函数，
/// 不暴露配置）。注意单位是字节——早先这里与调用侧的口径都含糊，实际
/// 8_000 字节对 ASCII 约 2k token、对中文约 2.7k token
fn tool_result_limit(max_tokens: u32) -> usize {
    match max_tokens {
        0..=50_000 => 4_000,
        50_001..=200_000 => 8_000,
        _ => 16_000,
    }
}

/// 截断过长的 tool result（零成本；UTF-8 字符边界安全）
///
/// 预算按整个工具结果算（不是单个 Text 子块）——多个子块各自贴线会合计超标。
/// 只截 Text 子块；Image 子块不截（大小防线在产出侧：read_file 50MB 闸门 +
/// 投影层缩放，见 read_file/image.rs 的 MAX_IMAGE_BYTES）。
pub(crate) fn constrain_tool_results(messages: &mut [Message], max_tokens: u32) {
    let limit = tool_result_limit(max_tokens);
    for message in messages
        .iter_mut()
        .filter(|message| message.kind == MessageKind::ToolResult)
    {
        let lengths: Vec<usize> = message
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::ToolResult { content, .. } => content
                    .iter()
                    .map(|sub| match sub {
                        ContentBlock::Text { text } => text.len(),
                        _ => 0,
                    })
                    .sum(),
                _ => 0,
            })
            .collect();
        let limits = fair_result_limits(&lengths, limit);
        for (block, block_limit) in message.content.iter_mut().zip(limits) {
            if let ContentBlock::ToolResult { content, .. } = block {
                truncate_result_content(content, block_limit);
            }
        }
    }
}

/// 把整条 ToolResult 消息的预算公平分给每个调用结果。
///
/// 先给所有结果均分；短结果未用完的份额继续回流给超长结果。并行工具批次
/// 因此不会出现“第一个结果吞掉全部预算，后续结果只剩空正文”。
fn fair_result_limits(lengths: &[usize], total: usize) -> Vec<usize> {
    let mut remaining = total;
    let mut limits = vec![0; lengths.len()];
    let mut active: Vec<usize> = lengths
        .iter()
        .enumerate()
        .filter_map(|(index, length)| (*length > 0).then_some(index))
        .collect();

    while !active.is_empty() {
        let share = remaining / active.len();
        if share == 0 {
            for index in active.into_iter().take(remaining) {
                limits[index] = 1;
            }
            break;
        }
        let mut next = Vec::new();
        let mut consumed_short = false;
        for index in active {
            if lengths[index] <= share {
                limits[index] = lengths[index];
                remaining = remaining.saturating_sub(lengths[index]);
                consumed_short = true;
            } else {
                next.push(index);
            }
        }
        if !consumed_short {
            let mut extra = remaining % next.len();
            for index in next {
                limits[index] = share + usize::from(extra > 0);
                extra = extra.saturating_sub(1);
            }
            break;
        }
        active = next;
    }
    limits
}

fn truncate_result_content(content: &mut [ContentBlock], limit: usize) {
    let mut used = 0usize;
    for sub in content.iter_mut() {
        let ContentBlock::Text { text } = sub else {
            continue;
        };
        let remaining = limit.saturating_sub(used);
        if text.len() > remaining {
            let original_len = text.len();
            text.truncate(text.floor_char_boundary(remaining));
            text.push_str(&format!(
                "\n[truncated: {original_len} bytes, kept {remaining}]"
            ));
            used = limit;
        } else {
            used += text.len();
        }
    }
}

/// 模型请求出口的统一清洗顺序：预算约束 → 工具配对 → 空消息清理。
pub(crate) fn sanitize_model_messages(messages: &mut Vec<Message>, max_tokens: u32) {
    constrain_tool_results(messages, max_tokens);
    normalize_tool_inputs(messages);
    ensure_tool_pairing(messages);
    messages.retain(|message| !message.content.is_empty());
}

/// fork/deferred agent 的上下文转交只需结构安全；额度由目标 Agent 自己应用。
pub(crate) fn sanitize_transferred_messages(messages: &mut Vec<Message>) {
    normalize_tool_inputs(messages);
    ensure_tool_pairing(messages);
    messages.retain(|message| !message.content.is_empty());
}

/// 工具调用历史必须能被下一轮原样重放。旧记录或异常输出里的非对象参数
/// 统一包进对象，并保留原值供模型判断，而不是把非法 JSON 形状发给 provider。
fn normalize_tool_inputs(messages: &mut [Message]) {
    for block in messages.iter_mut().flat_map(|message| &mut message.content) {
        let ContentBlock::ToolUse { input, .. } = block else {
            continue;
        };
        if !input.is_object() {
            *input = crate::agent::tools::args::into_object(std::mem::take(input));
        }
    }
}

/// 配对保证：无论历史如何，输出给 provider 的 messages 必须满足 Anthropic 的
/// 硬要求——**每个 tool_result 都要出现在紧接它那条 tool_use 之后的消息里**。
///
/// 两个方向都要做，而且是同一件事的两面：只做第一向会**造出**第二向的违规
/// （把 tool_use 删了、它的 tool_result 还留在原地 → 服务端 400：
/// `tool_use_id found in tool_result blocks ... must have a corresponding
/// tool_use block in the previous message`）。
/// - 方向一：assistant 里的 tool_use 若在**下一条**消息里没有对应结果 → 移除
///   （不伪造结果，只删「没有结果的调用」）
/// - 方向二：user 里的 tool_result 若在**上一条**消息里没有对应调用 → 换成一行
///   文本备注（直接删会让模型少看见一次工具结果，保留又会 400；备注是折中）
pub(crate) fn ensure_tool_pairing(messages: &mut [Message]) {
    use std::collections::HashSet;

    // 方向一：孤儿 tool_use
    let mut i = 0;
    while i < messages.len() {
        if messages[i].kind != MessageKind::Assistant {
            i += 1;
            continue;
        }
        // 下一条 user 消息里的 tool_result id 集合（owned，避免与 retain 的可变借用冲突）
        let covered: HashSet<String> = messages
            .get(i + 1)
            .map(|next| {
                next.content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        messages[i].content.retain(|b| match b {
            ContentBlock::ToolUse { id, .. } => covered.contains(id),
            _ => true,
        });
        i += 1;
    }

    // 方向二：孤儿 tool_result（上一条消息里没有对应 tool_use）
    for i in 0..messages.len() {
        if messages[i].kind != MessageKind::ToolResult {
            continue;
        }
        let available: HashSet<String> = if i == 0 {
            HashSet::new()
        } else {
            messages[i - 1]
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect()
        };
        for block in messages[i].content.iter_mut() {
            if let ContentBlock::ToolResult { tool_use_id, .. } = block
                && !available.contains(tool_use_id)
            {
                *block = ContentBlock::Text {
                    text: format!("[工具结果已丢弃：找不到对应的调用 {tool_use_id}]"),
                };
            }
        }
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// 双向配对：被拆散的一对（中间夹了别的消息 / tool_use 被删）不能在输出里
    /// 留下「无主的 tool_result」——服务端 400 的原文就是
    /// `tool_use_id found in tool_result blocks ... must have a corresponding
    /// tool_use block in the previous message`。这条钉住两个方向
    #[test]
    fn pairing_drops_both_sides_of_a_broken_pair() {
        // assistant(tool_use A) → 【注入的 user 文本】→ user(tool_result A)
        // 中间夹了一条消息：A 的结果不再「紧接」它的调用
        let mut messages = vec![
            tool_use_msg(&["A"]),
            Message::user("环境更新"),
            tool_result_msg(&["A"]),
        ];
        ensure_tool_pairing(&mut messages);
        assert!(
            !messages[0]
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. })),
            "没有紧邻结果的 tool_use 要移除"
        );
        assert!(
            messages[2]
                .content
                .iter()
                .all(|b| !matches!(b, ContentBlock::ToolResult { .. })),
            "失去调用的 tool_result 不能留在输出里（服务端会 400）"
        );
        assert!(
            messages[2]
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { .. })),
            "换成一行业务备注，别让模型完全看不见这里发生过什么"
        );
    }

    /// 完好的一对原样保留（校验不该动正常历史）
    #[test]
    fn pairing_keeps_intact_pairs() {
        let mut messages = vec![tool_use_msg(&["A", "B"]), tool_result_msg(&["A", "B"])];
        ensure_tool_pairing(&mut messages);
        let uses = messages[0].content.len();
        let results = messages[1].content.len();
        assert_eq!((uses, results), (2, 2), "完好的一对不能被拆");
    }

    fn tool_use_msg(ids: &[&str]) -> Message {
        Message::from_parts(
            wem_protocol::agent::message::MessageSender::new(
                wem_protocol::agent::message::MessageSender::ASSISTANT,
            ),
            MessageKind::Assistant,
            ids.iter()
                .map(|id| ContentBlock::ToolUse {
                    id: id.to_string(),
                    name: "x".into(),
                    input: serde_json::json!({}),
                })
                .collect(),
        )
    }

    fn tool_result_msg(ids: &[&str]) -> Message {
        Message::from_parts(
            wem_protocol::agent::message::MessageSender::new(
                wem_protocol::agent::message::MessageSender::TOOL,
            ),
            MessageKind::ToolResult,
            ids.iter()
                .map(|id| ContentBlock::ToolResult {
                    tool_use_id: id.to_string(),
                    content: vec![ContentBlock::Text { text: "ok".into() }],
                    is_error: false,
                    artifact: None,
                })
                .collect(),
        )
    }

    fn tool_use_ids(msg: &Message) -> Vec<&str> {
        msg.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn orphan_tool_use_removed() {
        // assistant 两个 tool_use，下一条 user 只回了一个 tool_result → 移除孤儿
        let mut msgs = vec![tool_use_msg(&["t1", "t2"]), tool_result_msg(&["t1"])];
        ensure_tool_pairing(&mut msgs);
        assert_eq!(tool_use_ids(&msgs[0]), vec!["t1"]);
    }

    #[test]
    fn tool_use_without_tool_result_message_removed() {
        // 下一条是纯文本 user（无 tool_result）→ 全部 tool_use 是孤儿
        let mut msgs = vec![tool_use_msg(&["t1"]), Message::user("hi")];
        ensure_tool_pairing(&mut msgs);
        assert!(tool_use_ids(&msgs[0]).is_empty());
    }

    #[test]
    fn paired_tool_use_kept() {
        // 配对完整 → 原样保留
        let mut msgs = vec![tool_use_msg(&["t1", "t2"]), tool_result_msg(&["t1", "t2"])];
        ensure_tool_pairing(&mut msgs);
        assert_eq!(tool_use_ids(&msgs[0]), vec!["t1", "t2"]);
    }

    #[test]
    fn non_object_tool_inputs_are_made_replayable() {
        let mut messages = vec![
            tool_use_msg(&["null", "raw"]),
            tool_result_msg(&["null", "raw"]),
        ];
        for (block, input) in messages[0].content.iter_mut().zip([
            serde_json::Value::Null,
            serde_json::Value::String(r#"{"files":"#.into()),
        ]) {
            let ContentBlock::ToolUse { input: slot, .. } = block else {
                panic!("expected tool use");
            };
            *slot = input;
        }

        sanitize_model_messages(&mut messages, 100_000);

        let inputs: Vec<&serde_json::Value> = messages[0]
            .content
            .iter()
            .map(|block| {
                let ContentBlock::ToolUse { input, .. } = block else {
                    panic!("expected tool use");
                };
                input
            })
            .collect();
        assert_eq!(
            inputs,
            vec![
                &serde_json::json!({ "_raw_arguments": null }),
                &serde_json::json!({ "_raw_arguments": r#"{"files":"# }),
            ]
        );
    }

    #[test]
    fn constrain_caps_long_text_and_marks() {
        // 超阈值截断并标注，Image 子块不动；只动 ToolResult 来源（按身份截断）
        let long_result = Message::from_parts(
            wem_protocol::agent::message::MessageSender::new(
                wem_protocol::agent::message::MessageSender::TOOL,
            ),
            MessageKind::ToolResult,
            vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: vec![
                    ContentBlock::Text {
                        text: "a".repeat(10_000),
                    },
                    ContentBlock::Image {
                        path: "x.png".into(),
                    },
                ],
                is_error: false,
                artifact: None,
            }],
        );
        // 用户消息带同体量的 ToolResult 块（历史遗留形态）→ 来源不是 ToolResult，不截
        let user_msg_with_result = Message::user("a".repeat(10_000));
        let mut msgs = vec![long_result, user_msg_with_result];
        constrain_tool_results(&mut msgs, 100_000); // limit = 8_000
        let ContentBlock::ToolResult { content, .. } = &msgs[0].content[0] else {
            panic!("应仍是 ToolResult");
        };
        let ContentBlock::Text { text } = &content[0] else {
            panic!("首块应是 Text")
        };
        assert!(text.len() < 10_000, "超长 Text 应被截断");
        assert!(text.contains("[truncated:"), "应标注截断");
        assert!(
            matches!(content[1], ContentBlock::Image { .. }),
            "Image 块不截"
        );
        let ContentBlock::Text { text } = &msgs[1].content[0] else {
            panic!()
        };
        assert_eq!(text.len(), 10_000, "User 来源的消息不截");
    }

    #[test]
    fn constrain_fairly_shares_budget_across_parallel_results() {
        let result = Message::from_parts(
            wem_protocol::agent::message::MessageSender::new(
                wem_protocol::agent::message::MessageSender::TOOL,
            ),
            MessageKind::ToolResult,
            vec![
                tool_result_block("t1", "a".repeat(10_000)),
                tool_result_block("t2", "b".repeat(10_000)),
                tool_result_block("t3", "c".repeat(10_000)),
            ],
        );
        let mut messages = vec![result];

        constrain_tool_results(&mut messages, 100_000);

        for block in &messages[0].content {
            let ContentBlock::ToolResult { content, .. } = block else {
                panic!("expected tool result");
            };
            let ContentBlock::Text { text } = &content[0] else {
                panic!("expected text");
            };
            assert!(text.len() > 2_000, "each result should keep a fair share");
            assert!(text.contains("[truncated:"), "oversized result is marked");
        }
    }

    #[test]
    fn fair_budget_redistributes_unused_short_result_capacity() {
        assert_eq!(
            fair_result_limits(&[100, 10_000, 10_000], 6_000),
            vec![100, 2_950, 2_950]
        );
    }

    #[test]
    fn transferred_context_drops_unpaired_assistant_messages() {
        let mut messages = vec![Message::user("keep"), tool_use_msg(&["orphan"])];

        sanitize_transferred_messages(&mut messages);

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text_content(), Some("keep"));
    }

    fn tool_result_block(tool_use_id: &str, text: String) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: tool_use_id.into(),
            content: vec![ContentBlock::Text { text }],
            is_error: false,
            artifact: None,
        }
    }
}
