//! 计量 — 字符估算 + provider 真实 usage 校准 + 快照
//!
//! 估算按 ASCII 比例分档（ASCII 约 4 字节/token，CJK 约 1 字/token）；每轮 provider 返回真实
//! input_tokens 时对账校准，快照是 context% 显示的唯一真数。

use std::collections::VecDeque;

use wem_protocol::agent::context::{CompactStatus, ContextUsageSample};
use wem_protocol::agent::message::{ContentBlock, Message, MessageKind};

use crate::agent::provider::ToolDef;

use super::entry::ContextEntry;

/// 单张图片的 token 粗估值（预算预判用；Anthropic (宽×高)/750、OpenAI 512px
/// tile 制，典型截图 1000+ token）
const IMAGE_TOKENS: u32 = 1000;
const USAGE_SAMPLE_CAPACITY: usize = 64;
const RECENT_USAGE_SNAPSHOT_LIMIT: usize = 20;

/// 用量快照（TUI ctx% 与 AgentEvent::Usage 的单一来源）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UsageSnapshot {
    /// 上下文已用（估算 + 校准后的值）
    pub(crate) used: u32,
    /// 上下文预算
    pub(crate) max: u32,
    /// 剩余
    pub(crate) remaining: u32,
    /// 后台压缩状态（状态栏轻量标记）
    pub(crate) compact: CompactStatus,
    /// system prompt 的本地估算。
    pub(crate) system_tokens: u32,
    /// 工具声明的本地估算。
    pub(crate) tools_tokens: u32,
    /// 运行时环境注入的本地估算。
    pub(crate) runtime_tokens: u32,
    /// Hook 注入的本地估算。
    pub(crate) hooks_tokens: u32,
    /// MessageView 的本地估算。
    pub(crate) messages_tokens: u32,
    /// 按来源分账（降序；「上下文被什么吃掉了」）
    pub(crate) by_kind: Vec<(MessageKind, u32)>,
    pub(crate) tools_over_budget: bool,
    pub(crate) last_usage: ContextUsageSample,
    pub(crate) recent_usage: Vec<ContextUsageSample>,
}

/// 用量状态（ContextManager 内部持有；校准漂移纠正）
#[derive(Debug, Default, Clone)]
pub(crate) struct UsageState {
    /// 最近一次 provider 真实 usage 的 input_tokens（校准锚点）
    last_input_tokens: Option<u32>,
    /// 建立锚点时对应的本地估算
    estimated_at_anchor: u32,
    /// 最近一轮估算值（calibrate 之间的增量跟踪）
    last_estimated: u32,
    /// 按来源的分账（reestimate 时更新，降序；snapshot 携带）
    by_kind: Vec<(MessageKind, u32)>,
    system_tokens: u32,
    tools_tokens: u32,
    runtime_tokens: u32,
    hooks_tokens: u32,
    messages_tokens: u32,
    recent_samples: VecDeque<ContextUsageSample>,
}

impl UsageState {
    pub(crate) fn tools_over_budget(&self, budget: u32) -> bool {
        self.tools_tokens > budget
    }

    /// provider 真实 usage 对账：记录锚点（估算值此刻应最接近真实）
    pub(crate) fn calibrate(
        &mut self,
        input_tokens: u32,
        output_tokens: u32,
        cached_input_tokens: u32,
        cache_creation_input_tokens: u32,
        context_budget: u32,
    ) {
        if input_tokens == 0
            && output_tokens == 0
            && cached_input_tokens == 0
            && cache_creation_input_tokens == 0
        {
            return;
        }
        self.estimated_at_anchor = self.last_estimated;
        self.last_input_tokens = Some(input_tokens);
        let sample = ContextUsageSample {
            input_tokens,
            output_tokens,
            cached_input_tokens,
            cache_creation_input_tokens,
            context_used: input_tokens,
            context_budget,
            system_tokens: self.system_tokens,
            tools_tokens: self.tools_tokens,
            runtime_tokens: self.runtime_tokens,
            hooks_tokens: self.hooks_tokens,
            messages_tokens: self.messages_tokens,
        };
        self.recent_samples.push_back(sample);
        if self.recent_samples.len() > USAGE_SAMPLE_CAPACITY {
            self.recent_samples.pop_front();
        }
    }

    /// 锚点失效（压缩折叠后调用）：旧锚点对应的输入已不存在，
    /// 保留它会让快照 used 恒取折叠前的大值——每次成功压缩都被误判压不动
    pub(crate) fn reset_anchor(&mut self) {
        self.last_input_tokens = None;
        self.estimated_at_anchor = 0;
    }

    /// 记账填满（超预算兜底用）：provider 报告超长说明真实用量 ≥ 预算，
    /// 把锚点与估算都填到上限——防「同一条超长请求被反复重发」
    ///（Codex 的教训：不填账就分不清「压缩后还超」和「估算没跟上」）。
    /// 填满后下一步组装预判必然触发压缩（填到窗口上限必超压缩线），口径一致
    pub(crate) fn fill_to_max(&mut self, max: u32) {
        self.last_input_tokens = Some(max);
        self.last_estimated = self.last_estimated.max(max);
        self.estimated_at_anchor = self.last_estimated;
    }

    /// 快照：优先用校准锚点 +（估算 - 锚定时估算）的漂移增量
    /// 「用户看到的占用」：校准锚点 + 估算漂移。压缩触发也读这个数——
    /// 只看本地估算会出现「显示 91% 却不触发」（provider 记的 token 比本地
    /// 估算多，差额一直挂在锚点上）
    pub(crate) fn used(&self) -> u32 {
        self.last_input_tokens
            .map_or(self.last_estimated, |actual| {
                actual.saturating_add(self.last_estimated.saturating_sub(self.estimated_at_anchor))
            })
    }

    pub(crate) fn snapshot(
        &self,
        max: u32,
        compact: CompactStatus,
        tools_over_budget: bool,
    ) -> UsageSnapshot {
        let used = self.used();
        UsageSnapshot {
            used,
            max,
            remaining: max.saturating_sub(used),
            compact,
            by_kind: self.by_kind.clone(),
            system_tokens: self.system_tokens,
            tools_tokens: self.tools_tokens,
            runtime_tokens: self.runtime_tokens,
            hooks_tokens: self.hooks_tokens,
            messages_tokens: self.messages_tokens,
            tools_over_budget,
            last_usage: self.recent_samples.back().copied().unwrap_or_default(),
            recent_usage: self
                .recent_samples
                .iter()
                .rev()
                .take(RECENT_USAGE_SNAPSHOT_LIMIT)
                .copied()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect(),
        }
    }

    /// 按 ModelContext 的有序条目重新计算各项用量。
    pub(crate) fn reestimate_entries(&mut self, entries: &[ContextEntry]) -> u32 {
        let mut system_tokens = 0;
        let mut tools_tokens = 0;
        let mut runtime_tokens = 0;
        let mut hooks_tokens = 0;
        let mut messages_tokens = 0;
        let mut by_kind: Vec<(MessageKind, u32)> = Vec::new();
        for entry in entries {
            match entry {
                ContextEntry::System(system) => {
                    system_tokens += estimate_text_tokens(system);
                }
                ContextEntry::ToolSet(tool_set) => {
                    tools_tokens += estimate_tools(tool_set.defs());
                }
                ContextEntry::Runtime { content, .. } => {
                    runtime_tokens += estimate_text_tokens(content);
                }
                ContextEntry::Hook(message) => {
                    hooks_tokens += estimate_tokens(std::slice::from_ref(message));
                }
                ContextEntry::Message(message) => {
                    let tokens = estimate_tokens(std::slice::from_ref(message));
                    messages_tokens += tokens;
                    match by_kind.iter_mut().find(|(kind, _)| *kind == message.kind) {
                        Some((_, value)) => *value += tokens,
                        None => by_kind.push((message.kind, tokens)),
                    }
                }
            }
        }
        let total = system_tokens + tools_tokens + runtime_tokens + hooks_tokens + messages_tokens;
        self.system_tokens = system_tokens;
        self.tools_tokens = tools_tokens;
        self.runtime_tokens = runtime_tokens;
        self.hooks_tokens = hooks_tokens;
        self.messages_tokens = messages_tokens;
        // 降序——吃掉预算最多的来源排前面
        by_kind.sort_by_key(|(_, v)| std::cmp::Reverse(*v));
        self.by_kind = by_kind;
        self.last_estimated = total;
        total
    }

    pub(crate) fn reestimate_messages(&mut self, messages: &[Message]) -> u32 {
        let entries = messages
            .iter()
            .cloned()
            .map(ContextEntry::Message)
            .collect::<Vec<_>>();
        self.reestimate_entries(&entries)
    }
}

/// 单个工具的声明估算：工具名、说明和 JSON schema 都会进入请求，按完整声明
/// 编码后估。工具面裁剪（按 schema 预算取舍可选来源）算的是同一笔账，
/// 必须用这同一份实现——两份算法一旦漂移，裁剪算得下、组装却超预算
pub(crate) fn estimate_tool(tool: &ToolDef) -> u32 {
    let encoded = serde_json::to_string(tool).unwrap_or_default();
    estimate_text_tokens(&encoded)
}

/// 工具列表的声明估算：逐个调用 estimate_tool 求和
fn estimate_tools(tools: &[ToolDef]) -> u32 {
    tools.iter().map(estimate_tool).sum()
}

pub(crate) fn estimate_entries(entries: &[ContextEntry]) -> u32 {
    let mut state = UsageState::default();
    state.reestimate_entries(entries)
}

/// 粗估消息列表的 token 数（沿用原算法）
pub(crate) fn estimate_tokens(messages: &[Message]) -> u32 {
    let mut total = 0u32;
    for msg in messages {
        for block in &msg.content {
            match block {
                ContentBlock::Text { text } => total += estimate_text_tokens(text),
                // 思考链占真实 token（工具轮还会回传），按同口径估算
                ContentBlock::Thinking { text, .. } => total += estimate_text_tokens(text),
                ContentBlock::ToolUse { name, input, .. } => {
                    total += estimate_text_tokens(name);
                    total += estimate_text_tokens(&input.to_string());
                }
                ContentBlock::ToolResult {
                    content, artifact, ..
                } => {
                    for sub in content {
                        match sub {
                            ContentBlock::Text { text } => total += estimate_text_tokens(text),
                            ContentBlock::Image { .. } => total += IMAGE_TOKENS,
                            _ => {}
                        }
                    }
                    if let Some(artifact) = artifact {
                        total += estimate_text_tokens(&artifact.model_reference());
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

/// 粗估文本 token：ASCII 约 4 字节/token，非 ASCII（CJK 等）约 1 字/token。
///
/// 单遍同时统计两类字符——这函数每个 step 对整份上下文的所有文本调用一次。
///
/// 非 ASCII 取「1 字 1 token」是**偏保守**的一侧：中文分词器实测约 0.7–1
/// token/字，而两侧出错的代价不对等——低估会让上下文悄悄超出预算被服务端
/// 拒（400），高估只是提前压缩。此前这一支写的是 `字节数 / 1.5`（注释却写
/// 「1.5 字符/token」）：一个汉字 3 字节 → 估成 2 token，中文为主的会话里
/// 把上下文夸大了 2 倍以上，默认压缩线被误触 → 白跑一次全量历史摘要
fn estimate_text_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_bytes = 0u32;
    let mut wide_chars = 0u32;
    for c in text.chars() {
        if c.is_ascii() {
            ascii_bytes += 1;
        } else {
            wide_chars += 1;
        }
    }
    (ascii_bytes as f32 / 4.0 + wide_chars as f32) as u32
}

#[cfg(test)]
mod tests {
    use super::{ContextEntry, RECENT_USAGE_SNAPSHOT_LIMIT, UsageState, estimate_tools};
    use crate::agent::provider::ToolDef;
    use wem_protocol::agent::context::CompactStatus;

    /// 显示与压缩触发必须同源：provider 记的 token 比本地估算多时，
    /// used 采信 provider 数（此前压缩只看本地估算，于是「显示 91% 却不触发」）
    #[test]
    fn used_prefers_calibrated_provider_tokens() {
        let mut state = UsageState::default();
        let _ = state.reestimate_entries(&[]);
        state.calibrate(900_000, 10, 0, 0, 1_000_000);
        assert_eq!(state.used(), 900_000);
        // 锚点之后本地估算长 1000：总量跟着涨（漂移增量），与快照完全一致
        state.last_estimated = 1_000;
        assert_eq!(state.used(), 901_000);
        let snapshot = state.snapshot(1_000_000, CompactStatus::default(), false);
        assert_eq!(snapshot.used, state.used());
    }

    #[test]
    fn tool_schema_is_part_of_the_context_estimate() {
        let tools = vec![ToolDef {
            name: "read_file".into(),
            description: "read a file".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"path": {"type": "string"}}
            }),
        }];
        assert!(estimate_tools(&tools) > 0);
    }

    #[test]
    fn calibrated_usage_tracks_estimate_growth() {
        let mut usage = UsageState {
            last_estimated: 100,
            ..Default::default()
        };
        usage.calibrate(120, 0, 0, 0, 1_000);
        usage.last_estimated = 150;

        let snapshot = usage.snapshot(1_000, CompactStatus::Idle, false);
        assert_eq!(snapshot.used, 170);

        usage.reset_anchor();
        let snapshot = usage.snapshot(1_000, CompactStatus::Idle, false);
        assert_eq!(snapshot.used, 150);
    }

    #[test]
    fn empty_provider_usage_does_not_replace_estimate() {
        let mut usage = UsageState {
            last_estimated: 321,
            ..Default::default()
        };
        usage.calibrate(0, 0, 0, 0, 1_000);

        assert_eq!(usage.snapshot(1_000, CompactStatus::Idle, false).used, 321);
    }

    #[test]
    fn usage_samples_are_bounded_and_snapshot_returns_recent_tail() {
        let mut usage = UsageState::default();
        for i in 1..=25u32 {
            usage.reestimate_entries(&[ContextEntry::System(format!(
                "system {i} {}",
                "x".repeat(i as usize)
            ))]);
            usage.calibrate(i, i + 1, i.saturating_sub(1), i.saturating_sub(2), 1_000);
        }

        let snapshot = usage.snapshot(1_000, CompactStatus::Idle, false);

        assert_eq!(snapshot.recent_usage.len(), RECENT_USAGE_SNAPSHOT_LIMIT);
        assert_eq!(snapshot.last_usage.input_tokens, 25);
        assert_eq!(snapshot.recent_usage.first().unwrap().input_tokens, 6);
    }
}
