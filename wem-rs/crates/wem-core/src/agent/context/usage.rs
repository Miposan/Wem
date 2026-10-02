//! 计量 — 字符估算 + provider 真实 usage 校准 + 快照
//!
//! 估算算法沿用原 compressor.rs（ASCII 比例分档）；每轮 provider 返回真实
//! input_tokens 时对账校准，快照是 context% 显示的唯一真数。

use wem_protocol::context::{CompactStatus, ViewedMessage};
use wem_protocol::message::{ContentBlock, Message};
use wem_protocol::session::MessageSource;

/// 单张图片的 token 粗估值（预算预判用；Anthropic (宽×高)/750、OpenAI 512px
/// tile 制，典型截图 1000+ token）
const IMAGE_TOKENS: u32 = 1000;

/// 用量快照（TUI ctx% 与 AgentEvent::Usage 的单一来源）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSnapshot {
    /// 上下文已用（估算 + 校准后的值）
    pub used: u32,
    /// 窗口上限
    pub max: u32,
    /// 剩余
    pub remaining: u32,
    /// 后台压缩状态（状态栏轻量标记）
    pub compact: CompactStatus,
    /// 按来源分账（降序；「上下文被什么吃掉了」）
    pub by_source: Vec<(MessageSource, u32)>,
}

impl UsageSnapshot {
    /// 占比（0-100，max=0 时 0）
    pub fn percent(&self) -> u32 {
        (self.used * 100).checked_div(self.max).unwrap_or(0)
    }
}

/// 用量状态（ContextManager 内部持有；校准漂移纠正）
#[derive(Debug, Default)]
pub(crate) struct UsageState {
    /// 最近一次 provider 真实 usage 的 input_tokens（校准锚点）
    last_input_tokens: Option<u32>,
    /// 最近一轮估算值（calibrate 之间的增量跟踪）
    last_estimated: u32,
    /// 按来源的分账（reestimate 时更新，降序；snapshot 携带）
    by_source: Vec<(MessageSource, u32)>,
}

impl UsageState {
    /// provider 真实 usage 对账：记录锚点（估算值此刻应最接近真实）
    pub(crate) fn calibrate(&mut self, input_tokens: u32, _output_tokens: u32) {
        self.last_input_tokens = Some(input_tokens);
    }

    /// 锚点失效（压缩折叠后调用）：旧锚点对应的输入已不存在，
    /// 保留它会让快照 used 恒取折叠前的大值——每次成功压缩都被误判压不动
    pub(crate) fn reset_anchor(&mut self) {
        self.last_input_tokens = None;
    }

    /// 记账填满（超窗兜底用）：provider 报告超长说明真实用量 ≥ 窗口，
    /// 把锚点与估算都填到上限——防「同一条超长请求被反复重发」
    ///（Codex 的教训：不填账就分不清「压缩后还超」和「估算没跟上」）。
    /// 填满后 hard 线的下一步组装预判必然触发压缩，两侧口径一致
    pub(crate) fn fill_to_max(&mut self, max: u32) {
        self.last_input_tokens = Some(max);
        self.last_estimated = self.last_estimated.max(max);
    }

    /// 快照：优先用校准锚点 +（估算 - 锚定时估算）的漂移增量
    pub(crate) fn snapshot(&self, max: u32, compact: CompactStatus) -> UsageSnapshot {
        let used = self.last_estimated.max(self.last_input_tokens.unwrap_or(0));
        UsageSnapshot {
            used,
            max,
            remaining: max.saturating_sub(used),
            compact,
            by_source: self.by_source.clone(),
        }
    }

    /// assemble 时全量重估（pipeline 调用；工具定义 token 占比稳定，粗估进 system 即可）。
    /// 按来源分账：每条消息的 token 归到它的来源——「上下文被什么吃掉了」可见，
    /// 预算仲裁与压缩策略的依据
    pub(crate) fn reestimate(&mut self, messages: &[ViewedMessage], system: &str) -> u32 {
        let mut total = estimate_text_tokens(system);
        let mut by_source: Vec<(MessageSource, u32)> = Vec::new();
        for viewed in messages {
            let tokens = estimate_tokens(std::slice::from_ref(&viewed.message));
            total += tokens;
            let key = viewed.source.unwrap_or(MessageSource::User);
            match by_source.iter_mut().find(|(s, _)| *s == key) {
                Some((_, v)) => *v += tokens,
                None => by_source.push((key, tokens)),
            }
        }
        // 降序——吃掉预算最多的来源排前面
        by_source.sort_by_key(|(_, v)| std::cmp::Reverse(*v));
        self.by_source = by_source;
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
