//! 计量 — 字符估算 + provider 真实 usage 校准 + 快照
//!
//! 估算按 ASCII 比例分档（ASCII 约 4 字节/token，CJK 约 1 字/token）；每轮 provider 返回真实
//! input_tokens 时对账校准，快照是 context% 显示的唯一真数。

use std::collections::VecDeque;

use crate::agent::context::CompactStatus;
use crate::agent::ledger::MessageKind;
use crate::vocabulary::ContentBlock;

use crate::agent::ledger::LedgerMessage;

use crate::agent::context::ContextEntry;
use crate::agent::estimate::{estimate_text_tokens, estimate_tools};

/// 单张图片的 token 粗估值（预算预判用；Anthropic (宽×高)/750、OpenAI 512px
/// tile 制，典型截图 1000+ token）
const IMAGE_TOKENS: u32 = 1000;
const USAGE_SAMPLE_CAPACITY: usize = 64;
const RECENT_USAGE_SAMPLE_LIMIT: usize = 20;

/// 最近一次 Provider usage 与当时上下文组成的观测样本：那一轮用掉多少，
/// 那一刻上下文被什么吃掉。内核侧形状，出线那份在 wem-protocol，
/// 由 daemon 逐字段翻过去。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageSample {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cached_input_tokens: u32,
    pub cache_creation_input_tokens: u32,
    pub context_used: u32,
    pub context_budget: u32,
    pub system_tokens: u32,
    pub tools_tokens: u32,
    pub runtime_tokens: u32,
    pub hooks_tokens: u32,
    pub messages_tokens: u32,
}

/// 用量采样（TUI ctx% 与 AgentUpdate::Usage 的单一来源）：当前占用与分账，
/// 加上最近几次 provider 单次上报的采样历史。出线的 ContextSnapshot、
/// Usage 事件与 AgentSnapshot.usage 都从这里取数——同一个量只有这一个出口。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageSamples {
    /// 上下文已用（估算 + 校准后的值）
    pub used: u32,
    /// 上下文预算
    pub max: u32,
    /// 后台压缩状态（状态栏轻量标记）
    pub compact: CompactStatus,
    /// system prompt 的本地估算。
    pub system_tokens: u32,
    /// 工具声明的本地估算。
    pub tools_tokens: u32,
    /// 运行时环境注入的本地估算。
    pub runtime_tokens: u32,
    /// Hook 注入的本地估算。
    pub hooks_tokens: u32,
    /// MessageView 的本地估算。
    pub messages_tokens: u32,
    /// 按来源分账（降序；「上下文被什么吃掉了」）
    pub by_kind: Vec<(MessageKind, u32)>,
    pub tools_over_budget: bool,
    pub last_usage: UsageSample,
    pub recent_usage: Vec<UsageSample>,
}

/// 一次 provider 对账：真实 input_tokens，以及建立锚点那一刻的本地估算。
/// 此后估算长多少，占用就跟着涨多少——这是「估算总是偏小」的补偿项
#[derive(Debug, Clone, Copy)]
struct Calibration {
    input_tokens: u32,
    estimated_at: u32,
}

/// 本地估算的分项。消息项随视图变（折叠、整表替换），其余四项只在组装时算
#[derive(Debug, Default, Clone, Copy)]
struct Estimate {
    system: u32,
    tools: u32,
    runtime: u32,
    hooks: u32,
    messages: u32,
}

impl Estimate {
    fn total(&self) -> u32 {
        self.system + self.tools + self.runtime + self.hooks + self.messages
    }
}

/// 上下文占用（ContextManager 内部持有的唯一计量）。
///
/// 对外只有一个问题有答案：占了多少（used）。估算与校准是它内部的两项，不各自
/// 公开成能被外部拿去比较的方法——同一个量给两个答案，压缩触发就会读一个、
/// 压完的判据读另一个。
///
/// 视图一变（折叠、整表替换、清空）必须成对做两件事：作废锚点（旧锚点描述的
/// 那份上下文已经不存在，留着它占用会钉在折叠前的大值上），再按新视图重算。
#[derive(Debug, Default, Clone)]
pub(crate) struct ContextUsage {
    /// 最近一次 provider 真实 usage 的对账点（None = 只有本地估算）
    calibration: Option<Calibration>,
    estimate: Estimate,
    /// 按来源的分账（消息分项，降序；snapshot 携带）
    by_kind: Vec<(MessageKind, u32)>,
    recent_samples: VecDeque<UsageSample>,
}

impl ContextUsage {
    /// 占用了多少 —— 唯一出口。压缩决策、状态栏、/status 读的都是它
    pub(crate) fn used(&self) -> u32 {
        let estimate = self.estimate.total();
        match self.calibration {
            Some(calibration) => calibration
                .input_tokens
                .saturating_add(estimate.saturating_sub(calibration.estimated_at)),
            None => estimate,
        }
    }

    pub(crate) fn tools_over_budget(&self, budget: u32) -> bool {
        self.estimate.tools > budget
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
        let estimated_at = self.estimate.total();
        self.calibration = Some(Calibration {
            input_tokens,
            estimated_at,
        });
        let sample = UsageSample {
            input_tokens,
            output_tokens,
            cached_input_tokens,
            cache_creation_input_tokens,
            context_used: input_tokens,
            context_budget,
            system_tokens: self.estimate.system,
            tools_tokens: self.estimate.tools,
            runtime_tokens: self.estimate.runtime,
            hooks_tokens: self.estimate.hooks,
            messages_tokens: self.estimate.messages,
        };
        self.recent_samples.push_back(sample);
        if self.recent_samples.len() > USAGE_SAMPLE_CAPACITY {
            self.recent_samples.pop_front();
        }
    }

    /// 锚点作废（视图变了：折叠、整表替换、清空）：旧锚点对应的输入已不存在
    pub(crate) fn reset_anchor(&mut self) {
        self.calibration = None;
    }

    /// 记账填满（超预算兜底用）：provider 报告超长说明真实用量 ≥ 预算，
    /// 把锚点填到上限——防「同一条超长请求被反复重发」
    ///（Codex 的教训：不填账就分不清「压缩后还超」和「估算没跟上」）。
    /// 锚点按当前估算建立，所以填满后 used 恒等于窗口上限：下一步组装预判必然触线
    pub(crate) fn fill_to_max(&mut self, max: u32) {
        self.calibration = Some(Calibration {
            input_tokens: max,
            estimated_at: self.estimate.total(),
        });
    }

    /// 快照：界面与 /status 的形状。used 取自 used()，不另算一份
    pub(crate) fn snapshot(
        &self,
        max: u32,
        compact: CompactStatus,
        tools_over_budget: bool,
    ) -> UsageSamples {
        let used = self.used();
        UsageSamples {
            used,
            max,
            compact,
            by_kind: self.by_kind.clone(),
            system_tokens: self.estimate.system,
            tools_tokens: self.estimate.tools,
            runtime_tokens: self.estimate.runtime,
            hooks_tokens: self.estimate.hooks,
            messages_tokens: self.estimate.messages,
            tools_over_budget,
            last_usage: self.recent_samples.back().copied().unwrap_or_default(),
            recent_usage: self
                .recent_samples
                .iter()
                .rev()
                .take(RECENT_USAGE_SAMPLE_LIMIT)
                .copied()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect(),
        }
    }

    /// 按 ModelContext 重新计算估算（组装管线每圈调用一次）。
    /// system 与工具声明从字段取——它们恒在且唯一，不是条目
    pub(crate) fn reestimate_entries(&mut self, context: &super::super::manager::ModelContext) {
        let mut estimate = Estimate::default();
        estimate.system = estimate_text_tokens(&context.system);
        estimate.tools = estimate_tools(context.tool_set.defs());
        for entry in &context.entries {
            match entry {
                ContextEntry::Runtime { content, .. } => {
                    estimate.runtime += estimate_text_tokens(content);
                }
                ContextEntry::Hook(message) => {
                    estimate.hooks += estimate_tokens(std::slice::from_ref(message));
                }
                // 消息单独分账（tally_messages）：条目里混着固定项，一起数会把
                // 两种口径搅进一个循环
                ContextEntry::Message(_) => {}
            }
        }
        let (messages, by_kind) =
            tally_messages(context.entries.iter().filter_map(|entry| match entry {
                ContextEntry::Message(message) => Some(message),
                _ => None,
            }));
        estimate.messages = messages;
        self.estimate = estimate;
        self.by_kind = by_kind;
    }

    /// 只按消息视图重算消息项（视图折叠 / 整表替换后立刻调用）。
    /// 固定项（system、工具声明、环境、hook）保持上次组装的值——折叠改的是
    /// 消息，不是它们；清零会让占用凭空掉一截，等下次组装再涨回来
    pub(crate) fn reestimate_view(&mut self, view: &[LedgerMessage]) {
        let (messages, by_kind) = tally_messages(view.iter());
        self.estimate.messages = messages;
        self.by_kind = by_kind;
    }
}

/// 消息的分账：总量 + 按来源降序（吃掉预算最多的来源排前面）
fn tally_messages<'a>(
    messages: impl Iterator<Item = &'a LedgerMessage>,
) -> (u32, Vec<(MessageKind, u32)>) {
    let mut total = 0u32;
    let mut by_kind: Vec<(MessageKind, u32)> = Vec::new();
    for message in messages {
        let tokens = estimate_tokens(std::slice::from_ref(message));
        total += tokens;
        match by_kind.iter_mut().find(|(kind, _)| *kind == message.kind()) {
            Some((_, value)) => *value += tokens,
            None => by_kind.push((message.kind(), tokens)),
        }
    }
    by_kind.sort_by_key(|(_, value)| std::cmp::Reverse(*value));
    (total, by_kind)
}

/// 粗估消息列表的 token 数（沿用原算法）
pub(crate) fn estimate_tokens(messages: &[LedgerMessage]) -> u32 {
    let mut total = 0u32;
    for msg in messages {
        for block in msg.content() {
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

#[cfg(test)]
mod tests {
    use super::{
        CompactStatus, ContextEntry, ContextUsage, LedgerMessage, RECENT_USAGE_SAMPLE_LIMIT,
    };
    use crate::agent::context::manager::ModelContext;
    use crate::agent::estimate::estimate_tools;
    use crate::agent::tools::{AgentToolSet, ToolRegistry};
    use crate::provider::ToolDef;

    /// 只关心条目的测试上下文：空 system、空工具面（两项估算都为 0）
    fn context_of(entries: Vec<ContextEntry>) -> ModelContext {
        ModelContext {
            system: String::new(),
            tool_set: AgentToolSet::resolve(&ToolRegistry::new(), &[], &[], &[], 0),
            entries,
        }
    }

    /// 估算到 1 字 1 token 的一段正文（CJK 按字计）
    fn prose(units: usize) -> LedgerMessage {
        LedgerMessage::user("字".repeat(units))
    }

    /// 显示与压缩触发必须同源：provider 记的 token 比本地估算多时 used 采信
    /// provider 数；此后视图每长一 token，占用跟着长一 token
    #[test]
    fn used_prefers_calibrated_provider_tokens() {
        let mut usage = ContextUsage::default();
        usage.calibrate(900_000, 10, 0, 0, 1_000_000);
        assert_eq!(usage.used(), 900_000);
        usage.reestimate_view(&[prose(1_000)]);
        assert_eq!(usage.used(), 901_000, "锚点 + 视图增量");
        assert_eq!(
            usage
                .snapshot(1_000_000, CompactStatus::default(), false)
                .used,
            usage.used()
        );
    }

    /// 视图变了锚点就作废：旧锚点描述的那份上下文已经不在，留着它占用会钉在
    /// 折叠前那个大值上（每次压缩都被误判压不动）
    #[test]
    fn reset_anchor_falls_back_to_the_estimate_of_the_view() {
        let mut usage = ContextUsage::default();
        usage.reestimate_view(&[prose(100)]);
        usage.calibrate(120, 0, 0, 0, 1_000);
        assert_eq!(usage.used(), 120);

        usage.reestimate_view(&[prose(150)]);
        assert_eq!(usage.used(), 170, "锚点 + 视图增量");

        usage.reset_anchor();
        assert_eq!(usage.used(), 150, "锚点作废后只剩估算");
    }

    /// 折叠后只重算消息项：system 与工具声明没变，不该被清零
    #[test]
    fn reestimate_view_keeps_the_fixed_buckets() {
        let mut usage = ContextUsage::default();
        usage.reestimate_entries(&ModelContext {
            system: "字".repeat(100),
            ..context_of(vec![ContextEntry::Message(prose(100))])
        });
        assert_eq!(usage.used(), 200);

        usage.reestimate_view(&[prose(10)]);

        let snapshot = usage.snapshot(1_000, CompactStatus::Idle, false);
        assert_eq!(snapshot.system_tokens, 100);
        assert_eq!(snapshot.messages_tokens, 10);
        assert_eq!(snapshot.used, 110);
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
    fn empty_provider_usage_does_not_replace_estimate() {
        let mut usage = ContextUsage::default();
        usage.reestimate_view(&[prose(321)]);
        usage.calibrate(0, 0, 0, 0, 1_000);

        assert_eq!(usage.snapshot(1_000, CompactStatus::Idle, false).used, 321);
    }

    /// 超窗兜底：填到上限后占用恒等于窗口（否则同一条超长请求会被反复重发）
    #[test]
    fn fill_to_max_pins_used_at_the_budget() {
        let mut usage = ContextUsage::default();
        usage.reestimate_view(&[prose(321)]);
        usage.fill_to_max(1_000);

        assert_eq!(usage.used(), 1_000);
    }

    #[test]
    fn usage_samples_are_bounded_and_snapshot_returns_recent_tail() {
        let mut usage = ContextUsage::default();
        for i in 1..=25u32 {
            usage.reestimate_entries(&ModelContext {
                system: format!("system {i} {}", "x".repeat(i as usize)),
                ..context_of(Vec::new())
            });
            usage.calibrate(i, i + 1, i.saturating_sub(1), i.saturating_sub(2), 1_000);
        }

        let snapshot = usage.snapshot(1_000, CompactStatus::Idle, false);

        assert_eq!(snapshot.recent_usage.len(), RECENT_USAGE_SAMPLE_LIMIT);
        assert_eq!(snapshot.last_usage.input_tokens, 25);
        assert_eq!(snapshot.recent_usage.first().unwrap().input_tokens, 6);
    }
}
