//! 计量 — 字符估算 + provider 真实 usage 校准 + 快照
//!
//! 估算算法沿用原 compressor.rs（ASCII 比例分档）；每轮 provider 返回真实
//! input_tokens 时对账校准，快照是 context% 显示的唯一真数。

use wem_protocol::message::{ContentBlock, Message};

/// 单张图片的 token 粗估值（预算预判用；Anthropic (宽×高)/750、OpenAI 512px
/// tile 制，典型截图 1000+ token）
const IMAGE_TOKENS: u32 = 1000;

/// 用量快照（get_context_remaining 工具 + TUI ctx% + AgentEvent::Usage 的单一来源）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageSnapshot {
    /// 上下文已用（估算 + 校准后的值）
    pub used: u32,
    /// 窗口上限
    pub max: u32,
    /// 剩余
    pub remaining: u32,
}

impl UsageSnapshot {
    /// 占比（0-100，max=0 时 0）
    pub fn percent(&self) -> u32 {
        if self.max == 0 { 0 } else { self.used * 100 / self.max }
    }

    /// 渲染成 token_budget 来源的上下文片段（get_context_remaining 工具输出）
    pub fn render_fragment(&self) -> String {
        format!(
            "tokens used: {}, max: {}, remaining: {} ({}% used)",
            self.used, self.max, self.remaining, self.percent()
        )
    }
}

/// 用量状态（ContextManager 内部持有；校准漂移纠正）
#[derive(Debug, Default)]
pub(crate) struct UsageState {
    /// 最近一次 provider 真实 usage 的 input_tokens（校准锚点）
    last_input_tokens: Option<u32>,
    /// 最近一轮估算值（calibrate 之间的增量跟踪）
    last_estimated: u32,
}

impl UsageState {
    pub(crate) fn add_result(&mut self, content_chars: usize, _is_error: bool) {
        // 工具结果进历史后，下一轮 assemble 会整体重估；
        // 这里维护增量（当前实现：估算在 assemble 时全量重算，无增量状态）
        let _ = content_chars;
    }

    /// provider 真实 usage 对账：记录锚点（估算值此刻应最接近真实）
    pub(crate) fn calibrate(&mut self, input_tokens: u32, _output_tokens: u32) {
        self.last_input_tokens = Some(input_tokens);
    }

    /// 快照：优先用校准锚点 +（估算 - 锚定时估算）的漂移增量
    pub(crate) fn snapshot(&self, max: u32) -> UsageSnapshot {
        let used = self.last_estimated.max(self.last_input_tokens.unwrap_or(0));
        UsageSnapshot {
            used,
            max,
            remaining: max.saturating_sub(used),
        }
    }

    /// assemble 时全量重估（pipeline 调用；工具定义 token 占比稳定，粗估进 system 即可）
    pub(crate) fn reestimate(&mut self, messages: &[Message], system: &str) -> u32 {
        let mut total = estimate_text_tokens(system);
        total += estimate_tokens(messages);
        self.last_estimated = total;
        total
    }
}

/// 粗估消息列表的 token 数（沿用原算法）
pub fn estimate_tokens(messages: &[Message]) -> u32 {
    let mut total = 0u32;
    for msg in messages {
        for block in &msg.content {
            match block {
                ContentBlock::Text { text } => total += estimate_text_tokens(text),
                // 思考链占真实 token（工具轮还会回传），按同口径估算
                ContentBlock::Thinking { text } => total += estimate_text_tokens(text),
                ContentBlock::ToolUse { name, input, .. } => {
                    total += estimate_text_tokens(name);
                    total += estimate_text_tokens(&input.to_string());
                }
                ContentBlock::ToolResult { content, .. } => {
                    for sub in content {
                        match sub {
                            ContentBlock::Text { text } => total += estimate_text_tokens(text),
                            ContentBlock::Image { .. } => total += IMAGE_TOKENS,
                            _ => {}
                        }
                    }
                }
                // 图片按张粗估：Anthropic (宽×高)/750、OpenAI 512px tile 制，
                // 典型截图量级 1000+ token；此处只做预算预判，不做计费
                ContentBlock::Image { .. } => total += IMAGE_TOKENS,
            }
        }
    }
    total
}

/// 粗估文本 token：高 ASCII（>80%）约 4 字符/token，低 ASCII（CJK 为主）约 1.5 字符/token
pub(crate) fn estimate_text_tokens(text: &str) -> u32 {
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
