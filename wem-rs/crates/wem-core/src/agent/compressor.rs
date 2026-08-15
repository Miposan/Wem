//! Context Manager — 上下文窗口管理
//!
//! 当对话历史接近上下文窗口上限时，通过分层策略压缩：
//!
//! 1. **截断**：将过长的 tool result 截断到动态阈值（随上下文窗口分档，见
//!    [`MAX_TOOL_RESULT_CHARS_SMALL`] / [`MAX_TOOL_RESULT_CHARS_MID`] / [`MAX_TOOL_RESULT_CHARS_LARGE`]）。
//!    这是零成本操作，不需要 LLM 调用。
//!
//! 2. **摘要**：如果截断后仍超限（85% 阈值），用 LLM 对早期对话生成摘要，
//!    保留最近 4 条消息不压缩（确保当前任务的上下文完整）。
//!

use crate::agent::provider::{ContentBlock, Message, Provider};

/// Tool result 截断阈值：随上下文窗口动态调整（参考 Claude Code 两层阈值思路）。
/// 窗口越大，历史消息里保留的 tool result 越长——避免小窗口时信息过剩、
/// 大窗口时 4K 固定阈值白白丢弃有效内容。
/// - 窗口 ≤ 50K   → 4K（紧凑，小窗口优先保住对话主线）
/// - 窗口 ≤ 200K  → 8K（常用：deepseek-v4-flash[1M] 走这个档位偏保守）
/// - 窗口 > 200K  → 16K（大窗口：长 tool result 有价值）
const MAX_TOOL_RESULT_CHARS_SMALL: usize = 4000;
const MAX_TOOL_RESULT_CHARS_MID: usize = 8000;
const MAX_TOOL_RESULT_CHARS_LARGE: usize = 16_000;

// ─── 上下文管理器 ──────────────────────────────────────────────

/// 上下文管理器，跟踪 token 预算并决定是否需要压缩。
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

    /// 判断是否需要压缩：消息 tokens + system tokens > max_tokens × 85%
    pub fn needs_compression(&self, messages: &[Message], system_tokens: u32) -> bool {
        let msg_tokens = Self::estimate_tokens(messages);
        let total = msg_tokens + system_tokens;
        total > (self.max_tokens as f32 * 0.85) as u32
    }

    /// 截断消息中过长的 tool result 内容块。
    /// 返回被截断的块数。阈值按上下文窗口动态调整（见 [`Self::tool_result_limit`]）。
    pub fn truncate_tool_results(&self, messages: &mut [Message]) -> usize {
        let limit = self.tool_result_limit();
        let mut count = 0;
        for msg in messages.iter_mut() {
            for block in msg.content.iter_mut() {
                if let ContentBlock::ToolResult { content, .. } = block
                    && content.len() > limit {
                        let original_len = content.len();
                        // 截断必须落在 UTF-8 字符边界（tool result 可能是中文等多字节文本，
                        // 直接 truncate 会 panic "is_char_boundary"）
                        content.truncate(content.floor_char_boundary(limit));
                        content.push_str(&format!("\n[truncated from {} chars]", original_len));
                        count += 1;
                    }
            }
        }
        count
    }

    /// 按上下文窗口决定 tool result 截断阈值（分档，参考 Claude Code 两层阈值）
    fn tool_result_limit(&self) -> usize {
        match self.max_tokens {
            0..=50_000 => MAX_TOOL_RESULT_CHARS_SMALL,
            50_001..=200_000 => MAX_TOOL_RESULT_CHARS_MID,
            _ => MAX_TOOL_RESULT_CHARS_LARGE,
        }
    }

    // ─── LLM 摘要压缩 ─────────────────────────────────────────

    /// 压缩对话历史（不改写传入数据，返回压缩结果）。
    ///
    /// 保留最近 4 条消息，对其余消息用 LLM 生成一段摘要。
    /// 摘要生成失败返回 None（历史保持原样，下轮再试）。
    pub async fn compress(
        &self,
        messages: &[Message],
        system: &str,
        provider: &dyn Provider,
        model: Option<&str>,
    ) -> Option<CompactOutcome> {
        if messages.len() <= 4 {
            return None;
        }

        // 压缩边界必须对齐到 tool 配对的完整边界：保留的第一条消息不能是
        // tool_result（它依赖前面被裁掉的 assistant tool_use，否则产生孤儿
        // tool_result，下次请求会触发 Anthropic/DeepSeek 端点 400 "tool use
        // concurrency issues"）。向后跳过连续的 tool_result 消息，直到遇到
        // assistant（配对起点）或纯文本 user。
        let mut split_point = messages.len().saturating_sub(4);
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
             Keep key facts, decisions, and results.\n\n{}",
            summary_text
        ))];

        let summary = provider
            .complete(system, &summary_prompt, 0.3, model)
            .await
            .ok()?;
        let summary_msg = Message::user(format!("[Summary of earlier conversation: {summary}]"));

        let mut derived = Vec::with_capacity(retained_tail.len() + 1);
        derived.push(summary_msg.clone());
        derived.extend(retained_tail);
        Some(CompactOutcome { summary: summary_msg, derived })
    }
}

// ─── 压缩结果 ──────────────────────────────────────────────────

/// 压缩结果：摘要消息 + 压缩后的派生视图（摘要 + 保留尾部）。
/// 调用方负责把摘要作为 CompactBoundary 事件追加进事件流并刷新内存缓存。
#[derive(Debug, Clone)]
pub struct CompactOutcome {
    /// 摘要消息（事件流 CompactBoundary 的载荷，派生时作为历史头部）
    pub summary: Message,
    /// 压缩后的完整派生视图 = [summary] + retained_tail
    pub derived: Vec<Message>,
}

// ─── Token 估算 ──────────────────────────────────────────────

/// 粗略估算文本的 token 数。
/// 根据文本中 ASCII 字符的比例采用不同的估算比例：
/// - 高 ASCII（>80%）：约 4 字符/token（英文为主）
/// - 低 ASCII（≤80%）：约 1.5 字符/token（中文等 CJK 为主）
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
