//! ContextUnit — 压缩使用的工作单元
//!
//! 消息是持久事实的最小单位，但不适合直接作为压缩边界。一个 assistant
//! 工具调用和它的结果必须一起保留或一起折叠，否则 Provider 会收到孤儿
//! tool_use/tool_result。这里把有效消息派生成原子工作单元，压缩只落在单元间。

use crate::agent::ledger::MessageKind;
use wem_provider::ContentBlock;

use crate::agent::ledger::LedgerMessage;

use crate::agent::context::metering::usage::estimate_tokens;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ContextUnit {
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// 把消息列表切成不会被折叠拆开的连续单元。
fn segment_messages(messages: &[LedgerMessage]) -> Vec<ContextUnit> {
    let mut units = Vec::new();
    let mut index = 0;

    while index < messages.len() {
        let start = index;
        // 工具调用与其结果必须同进同出：以「带 ToolUse 的 assistant 消息」
        // 起头时，把紧随其后的工具结果一起吞进本单元
        let is_tool_batch = messages[index].kind() == MessageKind::Assistant
            && messages[index]
                .content()
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
        index += 1;

        if is_tool_batch {
            while index < messages.len()
                && messages[index].kind() == MessageKind::ToolResult
                && messages[index]
                    .content()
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
/// keep_tail_messages 是保留的尾部**消息条数**（0 = 全量压缩，空尾合法，手动
/// 压缩用）。条数从尾部数，边界只能落在单元边界上：数够条数后向前让位到最近的
/// 单元起点，工具调用不会与它的结果被切开。
///
/// 单位是消息条数而不是单元数：范围由热区按消息算出（hot_boundary），两个调用
/// 方传进来的也都是条数。此前这里当单元数用，工具密集的历史尾部被多留一截，
/// 压得比算的少，压完仍贴着压缩线（更糟时 retained >= 单元总数，直接报「工作
/// 单元太少，无需压缩」）
pub(crate) fn select_compact_split(
    messages: &[LedgerMessage],
    keep_tail_messages: usize,
) -> Option<(&[LedgerMessage], &[LedgerMessage])> {
    let units = segment_messages(messages);
    if units.is_empty() {
        return None;
    }

    let retained = keep_tail_messages.min(messages.len());
    // 保留 0 条 = 明确的全量压缩（空尾合法）
    if retained == 0 {
        return Some((messages, &[]));
    }

    if retained >= messages.len() {
        return None;
    }

    let split = messages.len() - retained;
    // 向前让位到最近的单元起点：宁可多留一条，不把调用与结果切开
    let split_point = units
        .iter()
        .rev()
        .find(|unit| unit.start <= split)
        .map_or(0, |unit| unit.start);
    Some((&messages[..split_point], &messages[split_point..]))
}

/// 压缩范围的上界：cutoff 之前的内容进入压缩，cutoff 起是保留的尾部。
///
/// 从尾部往回累计 token，越过热区的那条消息进范围。范围只有这一处定义——机械
/// 折叠与 LLM 摘要压的是同一段，它不能取决于哪一方能不能成。
///
/// 两条约束：范围不从工具结果中间开始（边界落在结果上时向前让位，整轮调用一起
/// 压）；尾部至少留最新一条（全量压缩是手动 /compact 的事，自动压缩不许把刚
/// 发生的事折掉）。整段历史都在热区里、或只剩一条可压时返回 None。
pub(super) fn hot_boundary(messages: &[LedgerMessage], hot_tokens: u32) -> Option<usize> {
    let mut used = 0u32;
    let mut crossing = None;
    for index in (0..messages.len()).rev() {
        used += estimate_tokens(&messages[index..index + 1]);
        if used > hot_tokens {
            crossing = Some(index);
            break;
        }
    }
    // 越过热区的是第 0 条：说明它之外的历史本就装得进热区，它才是要压的对象
    //（通常就是上一版压缩摘要）。不让位的话，折叠一次之后边界永远落回 0，于是
    // 再也算不出范围——正文占大头的历史折完就卡在七成不动，摘要永远发不出去
    let mut cutoff = match crossing? {
        0 if messages.len() > 1 => 1,
        index => index,
    };
    while cutoff < messages.len() && messages[cutoff].kind() == MessageKind::ToolResult {
        cutoff += 1;
    }
    (cutoff > 0 && cutoff < messages.len()).then_some(cutoff)
}

/// 压缩线：用量越过它就开始压缩（窗口 × 阈值）。唯一定义处——热区由它
/// 相减得到，两处各写一遍公式迟早漂移（浮点截断就已经让 200k 算出 29999）。
/// 只给 decide 用：阈值不出 compaction，管线就写不出第二个判据
pub(super) fn compact_line_tokens(context_budget: u32, compact_threshold: f32) -> u32 {
    (context_budget as f32 * compact_threshold) as u32
}

/// 摘要目标：压完要落到的用量（窗口的一半）。机械压缩只丢过程、正文一条不删，
/// 而正文本身就可能占掉大半个窗口——所以「离压缩线还差一个热区」并不等于
/// 「压够了」，压完仍高于这里就该把正文交给摘要去压。留一半的道理：热区就是
/// 压完剩下的那一段，它还要接着长；压完仍占着半个窗口以上，下一步很快就会
/// 又贴到线上，等于每步压一次、缓存每步失效。
pub(super) fn summary_target_tokens(context_budget: u32) -> u32 {
    context_budget / 2
}

/// 热区的下限：低于它一个并行工具批就能把热区占满（单条工具结果的上限是窗口的
/// 5%，一批最多 MAX_TOOL_CONCURRENCY 条），压完当场又贴回线上
const HOT_WINDOW_FLOOR_TOKENS: u32 = 8_000;

/// 热区：从历史尾部往回收算的 token 窗口。热区之前的内容是压缩范围，
/// 热区边界就是范围边界——机械摘要与 LLM 摘要共用这份口径。
///
/// 比例不是新旋钮：压缩线之上的工作空间就是热区，热区 = 窗口 − 压缩线（默认
/// 阈值 0.85 → 窗口的 15%），两个数说的是同一件事。于是「压完离压缩线还差一个
/// 热区」等价于「压完落在窗口的 70%」——这点余量够下一步再跑一轮工具而不立刻
/// 回线，也正是 decide 里那条入闸条件。
///
/// 只夹下限，不设上限：绝对上限与窗口无关，1M 窗口上热区会只剩 3.2%，落点上限
/// 被抬到 81.8%，等于根本没留余量。下限只为小窗口兜底：32k 窗口的 15% 只有
/// 4.8k，细到一个并行工具批就占满
pub(super) fn hot_window_tokens(context_budget: u32, compact_threshold: f32) -> u32 {
    context_budget
        .saturating_sub(compact_line_tokens(context_budget, compact_threshold))
        .max(HOT_WINDOW_FLOOR_TOKENS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 保留 0 个单元且无回填目标 = 全量压缩：空尾合法，不许下标越界
    #[test]
    fn compact_split_with_zero_retained_is_full_range() {
        let messages = vec![LedgerMessage::user("a"), LedgerMessage::user("b")];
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

    /// 热区跟着窗口走，没有绝对上限：比例由压缩线推出（阈值 0.85 → 15%）。
    /// 1M 窗口的热区是 150k 而不是原来的 32k——32k 在 1M 上只占 3.2%，落点上限
    /// 被抬到 81.8%，等于没留余量
    #[test]
    fn hot_window_follows_the_window_without_a_cap() {
        assert_eq!(hot_window_tokens(200_000, 0.85), 30_000, "15% of 200k");
        assert_eq!(hot_window_tokens(1_000_000, 0.85), 150_000, "15% of 1M");
        assert_eq!(hot_window_tokens(4_000_000, 0.85), 600_000);
        // 阈值变了比例跟着变：0.9 时热区就是 10%（同一个式子，不给第二个旋钮）
        assert_eq!(hot_window_tokens(200_000, 0.9), 20_000);
    }

    /// 小窗口走下限：32k 的 15% 只有 4.8k，细到一个并行工具批就能占满
    #[test]
    fn hot_window_floors_out_on_a_small_window() {
        assert_eq!(hot_window_tokens(32_000, 0.85), HOT_WINDOW_FLOOR_TOKENS);
        assert_eq!(hot_window_tokens(16_000, 0.85), HOT_WINDOW_FLOOR_TOKENS);
    }

    fn assistant_tool_call(id: &str) -> LedgerMessage {
        LedgerMessage::assistant_blocks(
            crate::agent::ledger::MessageSender::new(
                crate::agent::ledger::MessageSender::ASSISTANT,
            ),
            vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "read_file".into(),
                input: json!({"path": "src/main.rs"}),
            }],
        )
    }

    fn tool_result(id: &str) -> LedgerMessage {
        LedgerMessage::tool_results(
            crate::agent::ledger::MessageSender::new(crate::agent::ledger::MessageSender::TOOL),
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
            LedgerMessage::user("read"),
            assistant_tool_call("a"),
            tool_result("a"),
            LedgerMessage::user("next"),
        ];
        let units = segment_messages(&messages);

        assert_eq!(units.len(), 3);
        assert_eq!(units[1].start, 1);
        assert_eq!(units[1].end, 3);
    }

    /// 切分只落在单元边界上：留 1 条时，尾部让位到完整的一轮工具调用
    #[test]
    fn compact_split_breaks_only_on_unit_boundaries() {
        let messages = vec![
            LedgerMessage::user("read"),
            assistant_tool_call("a"),
            tool_result("a"),
            LedgerMessage::user("next"),
            assistant_tool_call("b"),
            tool_result("b"),
        ];

        let (old, tail) = select_compact_split(&messages, 1).unwrap();

        assert_eq!(old.len(), 4);
        assert_eq!(tail.len(), 2, "尾部必须是完整的一轮调用+结果");
        assert_eq!(tail[0].kind(), MessageKind::Assistant);
    }

    /// keep_tail 按消息条数算：数够条数再向前让位到单元起点。
    /// 按单元数算的话，工具密集的尾部会被多留一截——压得比算的少
    #[test]
    fn compact_split_keep_tail_counts_messages() {
        let messages = vec![
            LedgerMessage::user("read"),
            assistant_tool_call("a"),
            tool_result("a"),
            LedgerMessage::user("next"),
            assistant_tool_call("b"),
            tool_result("b"),
        ];

        let (old, tail) = select_compact_split(&messages, 3).unwrap();

        assert_eq!(old.len(), 3);
        assert_eq!(tail.len(), 3, "尾部从 next 起：一条正文 + 完整的一轮调用");
    }

    #[test]
    fn keeping_everything_does_not_compress() {
        let messages = vec![LedgerMessage::user("one"), LedgerMessage::user("two")];
        assert!(select_compact_split(&messages, 4).is_none());
    }

    /// 越过热区的是第 0 条（上一版摘要那种巨物）：范围让给它，尾部照留。
    /// 不让位的话折叠一次之后边界永远落回 0——正文占大头的历史折完就卡住，
    /// 摘要永远发不出去
    #[test]
    fn hot_boundary_takes_a_giant_first_message_into_the_range() {
        let digest = LedgerMessage::compact(
            crate::agent::ledger::MessageSender::new(crate::agent::ledger::MessageSender::USER),
            "字".repeat(60_000),
        );
        let messages = vec![digest, LedgerMessage::user("字".repeat(10_000))];

        assert_eq!(hot_boundary(&messages, 15_000), Some(1));
    }

    /// 整段历史都在热区里：没有范围
    #[test]
    fn hot_boundary_is_none_when_everything_fits() {
        let messages = vec![LedgerMessage::user("只有一句")];
        assert_eq!(hot_boundary(&messages, 100_000), None);
    }

    /// 尾部至少留最新一条：全量压缩是手动 /compact 的事，自动压缩不许把刚发生
    /// 的事折掉（只剩一条可压时等于全量，干脆不给范围）
    #[test]
    fn hot_boundary_never_folds_the_newest_message() {
        let messages = vec![LedgerMessage::user("字".repeat(100_000))];
        assert_eq!(hot_boundary(&messages, 15_000), None, "只有一条：没得压");

        let result = LedgerMessage::tool_result("call-1", "字".repeat(100_000), false);
        let messages = vec![LedgerMessage::user("字".repeat(100_000)), result];
        assert_eq!(
            hot_boundary(&messages, 15_000),
            None,
            "边界让到工具结果上就只剩全量压缩，不许"
        );
    }

    /// 边界落在工具结果上时向前让位：调用与结果整轮一起压，不留孤儿结果
    #[test]
    fn hot_boundary_does_not_split_tool_pairs() {
        let result = LedgerMessage::tool_result("call-1", "字".repeat(20_000), false);
        let messages = vec![
            LedgerMessage::user("字".repeat(20_000)),
            assistant_tool_call("a"),
            result,
            LedgerMessage::user("字".repeat(5_000)),
        ];

        // 越过点是那条工具结果：它进范围，尾部从它之后那条正文起
        assert_eq!(hot_boundary(&messages, 8_000), Some(3));
    }
}
