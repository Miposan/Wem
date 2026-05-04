//! Context Manager — 上下文窗口管理
//!
//! 分层策略：
//! 1. 截断过长的 tool result（无需 LLM 调用，零成本）
//! 2. LLM 摘要历史对话（兜底）

use crate::agent::provider::{ContentBlock, Message, Provider};

/// Tool result 内容超过此字符数时截断。
const MAX_TOOL_RESULT_CHARS: usize = 4000;

// ─── 上下文管理器 ──────────────────────────────────────────────

pub struct ContextManager {
    max_tokens: u32,
}

impl ContextManager {
    pub fn new(max_tokens: u32) -> Self {
        Self { max_tokens }
    }

    /// 粗估消息列表的 token 数
    pub fn estimate_tokens(messages: &[Message]) -> u32 {
        let mut total = 0u32;
        for msg in messages {
            for block in &msg.content {
                match block {
                    ContentBlock::Text { text } => {
                        total += estimate_text_tokens(text);
                    }
                    ContentBlock::ToolUse { name, input, .. } => {
                        total += estimate_text_tokens(name);
                        total += estimate_text_tokens(&input.to_string());
                    }
                    ContentBlock::ToolResult { content, .. } => {
                        total += estimate_text_tokens(content);
                    }
                }
            }
        }
        total
    }

    // ─── 压缩判断 ────────────────────────────────────────────

    pub fn needs_compression(&self, messages: &[Message], system_tokens: u32) -> bool {
        let msg_tokens = Self::estimate_tokens(messages);
        let total = msg_tokens + system_tokens;
        total > (self.max_tokens as f32 * 0.85) as u32
    }

    /// 截断消息中过长的 tool result 内容块。
    /// 返回被截断的块数。
    pub fn truncate_tool_results(messages: &mut [Message]) -> usize {
        let mut count = 0;
        for msg in messages.iter_mut() {
            for block in msg.content.iter_mut() {
                if let ContentBlock::ToolResult { content, .. } = block {
                    if content.len() > MAX_TOOL_RESULT_CHARS {
                        let original_len = content.len();
                        content.truncate(MAX_TOOL_RESULT_CHARS);
                        content.push_str(&format!("\n[truncated from {} chars]", original_len));
                        count += 1;
                    }
                }
            }
        }
        count
    }

    // ─── LLM 摘要压缩 ─────────────────────────────────────────

    pub async fn compress(
        &self,
        messages: &mut Vec<Message>,
        system: &str,
        provider: &dyn Provider,
        model: Option<&str>,
    ) -> Result<(), String> {
        if messages.len() <= 4 {
            return Ok(());
        }

        let split_point = messages.len().saturating_sub(4);
        let old_messages: Vec<Message> = messages.drain(..split_point).collect();

        let summary_text = old_messages
            .iter()
            .filter_map(|m| m.text_content())
            .collect::<Vec<_>>()
            .join("\n");

        let summary_prompt = vec![Message::user(format!(
            "Summarize the following conversation in a concise paragraph. \
             Keep key facts, decisions, and results.\n\n{}",
            summary_text
        ))];

        match provider
            .complete(system, &summary_prompt, 0.3, model)
            .await
        {
            Ok(summary) => {
                let summary_msg = Message::user(format!("[Summary of earlier conversation: {}]", summary));
                messages.insert(0, summary_msg);
            }
            Err(_) => {
                // 摘要失败，丢弃最早的消息（保留的已在 messages 里）
            }
        }

        Ok(())
    }
}

// ─── Token 估算 ──────────────────────────────────────────────

fn estimate_text_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let total_chars = text.chars().count() as f32;
    let ascii_count = text.chars().filter(|c| c.is_ascii()).count() as f32;
    let ascii_ratio = ascii_count / total_chars;
    if ascii_ratio > 0.8 {
        (text.len() as f32 / 4.0) as u32
    } else {
        (text.len() as f32 / 1.5) as u32
    }
}
