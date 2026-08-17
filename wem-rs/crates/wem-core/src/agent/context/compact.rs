//! 压缩 — 截断 + LLM 摘要 + boundary 追加
//!
//! 行动前组装时预判触发：
//! 摘要作为 compact_boundary 事件追加（历史永不改写），房间派生视图刷新为
//! 「摘要 + 保留尾部」。配对不变量：boundary 只落在 tool_use↔tool_result 配对完整边界。

use std::sync::Arc;

use tokio::sync::Mutex;

use wem_protocol::message::{ContentBlock, Message};

use super::ContextManager;
use crate::agent::chat_room::ChatRoom;
use crate::agent::loop_runner::PersistFn;
use crate::agent::provider::Provider;

/// 压缩结果：摘要消息 + 保留尾部（调用方组装派生视图）
#[derive(Debug, Clone)]
pub(crate) struct CompactOutcome {
    pub summary: Message,
    pub retained_tail: Vec<Message>,
}

/// Tool result 截断阈值：随上下文窗口分档（窗口大小的派生函数，不暴露配置）
fn tool_result_limit(max_tokens: u32) -> usize {
    match max_tokens {
        0..=50_000 => 4_000,
        50_001..=200_000 => 8_000,
        _ => 16_000,
    }
}

/// 第一层：截断过长的 tool result（零成本；UTF-8 字符边界安全）
///
/// 预算按整个工具结果算（不是单个 Text 子块）——多个子块各自贴线会合计超标。
/// 只截 Text 子块；Image 子块不截（大小防线在产出侧，file_read 限 3.75MB）。
pub(crate) fn truncate_tool_results(messages: &mut [Message], max_tokens: u32) {
    let limit = tool_result_limit(max_tokens);
    for msg in messages.iter_mut() {
        for block in msg.content.iter_mut() {
            if let ContentBlock::ToolResult { content, .. } = block {
                let mut used = 0usize;
                for sub in content.iter_mut() {
                    if let ContentBlock::Text { text } = sub {
                        let remaining = limit.saturating_sub(used);
                        if text.len() > remaining {
                            let original_len = text.len();
                            text.truncate(text.floor_char_boundary(remaining));
                            text.push_str(&format!("\n[truncated from {original_len} chars]"));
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

/// 第二层：LLM 摘要（生成失败返回 None，历史保持原样下轮再试）
pub(crate) async fn summarize(
    messages: &[Message],
    system: &str,
    provider: &dyn Provider,
    model: &str,
    keep_tail: usize,
) -> Option<CompactOutcome> {
    if messages.len() <= keep_tail {
        return None;
    }

    // 压缩边界对齐 tool 配对：保留的首条不能是 tool_result（孤儿 tool_result
    // 会触发 Anthropic/DeepSeek 端点 400 "tool use concurrency issues"）。
    // 向后跳过连续 tool_result，直到 assistant（配对起点）或纯文本 user。
    let mut split_point = messages.len().saturating_sub(keep_tail);
    while split_point < messages.len()
        && messages[split_point]
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
    {
        split_point += 1;
    }

    let old_messages: &[Message] = &messages[..split_point];
    let retained_tail: Vec<Message> = messages[split_point..].to_vec();

    let summary_text = old_messages
        .iter()
        .filter_map(|m| m.text_content())
        .collect::<Vec<_>>()
        .join("\n");
    let summary_prompt = vec![Message::user(format!(
        "Summarize the following conversation in a concise paragraph. \
         Keep key facts, decisions, and results.\n\n{summary_text}"
    ))];
    let summary = provider.complete(system, &summary_prompt, 0.3, Some(model)).await.ok()?;
    let summary_msg = Message::user(format!("[Summary of earlier conversation: {summary}]"));

    Some(CompactOutcome { summary: summary_msg, retained_tail })
}

/// 压缩入口：摘要 → 追加 boundary 事件 → 刷新房间派生视图
pub(crate) async fn compact(
    cm: &mut ContextManager,
    room: &Arc<Mutex<ChatRoom>>,
    chat_room_id: &str,
    actor: &str,
    provider: &dyn Provider,
    model: &str,
    persist: &PersistFn,
) {
    let messages = room.lock().await.messages.clone();
    let keep_tail = cm.policy().compact_keep_tail;
    let Some(outcome) = summarize(&messages, "", provider, model, keep_tail).await else {
        return; // 摘要失败：历史保持原样，下轮再试
    };
    // boundary 追加进事件流（历史不改写；agent_id 字段为多视角压缩预留）
    persist(chat_room_id, actor, crate::agent::chat_room::events::ChatRoomEvent::CompactBoundary {
        agent_id: None,
        summary: outcome.summary.clone(),
    });
    // 房间派生视图刷新：摘要 + 保留尾部
    room.lock().await.apply_compact(outcome.summary, outcome.retained_tail);
}
