//! 验证 — 组装出口的产物质检
//!
//! 发给 LLM 前的最后一道关：无论历史如何（中断产生的孤儿 tool_use、历史
//! 遗留、未来 hook/记忆注入的副作用），输出给 provider 的 messages 必须
//! 合法。与「组装（pipeline）/ 压缩（compact）/ 计量（usage）」并列的一等职责。
//!
//! 作用于带来源的组装视图（&mut [ViewedMessage]）：截断只动 ToolResult
//! 来源的消息——来源标记让「谁能被截断」从内容猜测变成身份判断。
//! 当前两条规则：
//! - 截断超长 tool_result（预算/长度修正，防止单条结果撑爆窗口）
//! - tool_use↔tool_result 配对（Anthropic 端点严格要求 assistant 的每个
//!   tool_use 在下一条 user 消息里有对应 tool_result，孤儿直接 400）

use wem_protocol::context::ViewedMessage;
use wem_protocol::message::{ContentBlock, Role};
use wem_protocol::session::MessageSource;

/// Tool result 截断阈值（**字节**）：随上下文窗口分档（窗口大小的派生函数，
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
/// 只截 Text 子块；Image 子块不截（大小防线在产出侧，file_read 限 3.75MB）。
pub(crate) fn truncate_tool_results(viewed: &mut [ViewedMessage], max_tokens: u32) {
    let limit = tool_result_limit(max_tokens);
    for v in viewed.iter_mut() {
        // 只动 ToolResult 来源（按身份截断，不碰用户消息与其他来源）
        if v.source != Some(MessageSource::ToolResult) {
            continue;
        }
        for block in v.message.content.iter_mut() {
            if let ContentBlock::ToolResult { content, .. } = block {
                let mut used = 0usize;
                for sub in content.iter_mut() {
                    if let ContentBlock::Text { text } = sub {
                        let remaining = limit.saturating_sub(used);
                        if text.len() > remaining {
                            let original_len = text.len();
                            text.truncate(text.floor_char_boundary(remaining));
                            text.push_str(&format!(
                                "\n[truncated: {original_len} bytes, kept {remaining}]"
                            ));
                            used = limit; // 预算耗尽，后续 Text 子块清空
                        } else {
                            used += text.len();
                        }
                    }
                }
            }
        }
    }
}

/// 配对保证：无论历史如何，输出给 provider 的 messages 必须 tool_use↔tool_result
/// 配对完整。孤儿 tool_use（下一条 user 消息无对应 tool_result）一律移除——
/// 不伪造结果，只删掉「没有结果的调用」。保留 text/thinking 等其他块。
pub(crate) fn ensure_tool_pairing(viewed: &mut [ViewedMessage]) {
    let mut i = 0;
    while i < viewed.len() {
        if viewed[i].message.role != Role::Assistant {
            i += 1;
            continue;
        }
        // 下一条 user 消息里的 tool_result id 集合（owned，避免与 retain 的可变借用冲突）
        let covered: std::collections::HashSet<String> = viewed
            .get(i + 1)
            .map(|next| {
                next.message.content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        // 移除无对应 tool_result 的 tool_use
        viewed[i].message.content.retain(|b| match b {
            ContentBlock::ToolUse { id, .. } => covered.contains(id),
            _ => true,
        });
        i += 1;
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::message::Message;

    fn tool_use_msg(ids: &[&str]) -> ViewedMessage {
        ViewedMessage::new(
            Message {
                role: Role::Assistant,
                content: ids
                    .iter()
                    .map(|id| ContentBlock::ToolUse {
                        id: id.to_string(),
                        name: "x".into(),
                        input: serde_json::json!({}),
                    })
                    .collect(),
            },
            None,
        )
    }

    fn tool_result_msg(ids: &[&str]) -> ViewedMessage {
        ViewedMessage::new(
            Message {
                role: Role::User,
                content: ids
                    .iter()
                    .map(|id| ContentBlock::ToolResult {
                        tool_use_id: id.to_string(),
                        content: vec![ContentBlock::Text { text: "ok".into() }],
                        is_error: false,
                    })
                    .collect(),
            },
            Some(MessageSource::ToolResult),
        )
    }

    fn tool_use_ids(msg: &ViewedMessage) -> Vec<&str> {
        msg.message.content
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
        let mut msgs = vec![
            tool_use_msg(&["t1"]),
            ViewedMessage::new(
                Message { role: Role::User, content: vec![ContentBlock::Text { text: "hi".into() }] },
                Some(MessageSource::User),
            ),
        ];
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
    fn truncate_caps_long_text_and_marks() {
        // 超阈值截断并标注，Image 子块不动；只动 ToolResult 来源（按身份截断）
        let long_result = ViewedMessage::new(
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: vec![
                        ContentBlock::Text { text: "a".repeat(10_000) },
                        ContentBlock::Image { path: "x.png".into() },
                    ],
                    is_error: false,
                }],
            },
            Some(MessageSource::ToolResult),
        );
        // 用户消息带同体量的 ToolResult 块（历史遗留形态）→ 来源不是 ToolResult，不截
        let user_msg_with_result = ViewedMessage::new(
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: "a".repeat(10_000) }],
            },
            Some(MessageSource::User),
        );
        let mut msgs = vec![long_result, user_msg_with_result];
        truncate_tool_results(&mut msgs, 100_000); // limit = 8_000
        let ContentBlock::ToolResult { content, .. } = &msgs[0].message.content[0] else {
            panic!("应仍是 ToolResult");
        };
        let ContentBlock::Text { text } = &content[0] else { panic!("首块应是 Text") };
        assert!(text.len() < 10_000, "超长 Text 应被截断");
        assert!(text.contains("[truncated:"), "应标注截断");
        assert!(matches!(content[1], ContentBlock::Image { .. }), "Image 块不截");
        let ContentBlock::Text { text } = &msgs[1].message.content[0] else { panic!() };
        assert_eq!(text.len(), 10_000, "User 来源的消息不截");
    }
}
