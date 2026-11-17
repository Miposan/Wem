//! 机械压缩层：折叠 / 丢弃冷区内容（不调模型）
//!
//! 依据：SWE-bench 上直接遮蔽工具观察，成本约为一半，解决率与 LLM 摘要相当
//! （The Complexity Trap）。所以顺序是「先做不花模型的减法，压不够再起摘要」，
//! 并且减法本身从轻到重分级，每一级做完都量折叠率——不够就升级，够了就停手。
//!
//! 所有动作只发生在派生的 ModelContext 里，账本一个字不动：折叠掉的正文仍在
//! 会话历史里，需要时用 history_search 取回。
//!
//! 级别（从轻到重）：
//! - M1 大结果折叠：冷区里正文 ≥ `MIN_DEMOTE_BYTES` 的工具结果换成一行指路
//! - M2 全量折叠：冷区里所有工具结果都换成一行指路（不限大小）
//! - M3 整批丢弃：冷区里「已完成且被后续同参数调用取代」的工具批整组删掉
//!
//! M1 起顺带丢掉冷区里的 reasoning 草稿：草稿不是事实（模型下一轮会重新想），
//! 体积却常常比正文还大，也没有「回取」的语义。
//!
//! 不动的东西：错误结果（它是证据）、热区（最近对话必须原样）。

use std::collections::BTreeSet;

use wem_protocol::message::{ContentBlock, Message, MessageKind};

/// 单条结果正文达到这么多字节才值得折叠：太短的结果，一行指路比正文更贵
const MIN_DEMOTE_BYTES: usize = 1_200;

/// 折叠级别（顺序即升级顺序：`Ord` 用来判断"是否已达到某级"）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MaskLevel {
    /// M1：只折叠冷区里的大结果
    LargeResults,
    /// M2：冷区所有工具结果都折叠
    AllResults,
    /// M3：再额外丢弃冷区里已完成且已被取代的工具批
    DropCompletedBatches,
}

/// 一次折叠的输入：热区大小 + 做到哪一级
#[derive(Debug, Clone, Copy)]
pub(crate) struct MaskStep {
    pub hot_tokens: u32,
    pub level: MaskLevel,
}

/// 折叠统计（进日志，用于算折叠率与观察实际效果）
#[derive(Debug, Default)]
pub(crate) struct MaskStats {
    /// 被换成指路行的工具结果条数
    pub folded_blocks: usize,
    /// 被折叠掉的正文总字节
    pub folded_bytes: usize,
    /// 被丢掉的 reasoning 块数量
    pub dropped_reasoning: usize,
    /// 被整批丢弃的工具批数量
    pub dropped_batches: usize,
}

/// 执行一级折叠。
///
/// 产物必须是确定的：同一份历史 + 同一级，必须折叠出同一段文字，否则前缀一抖，
/// 缓存从破口之后全部重算。
pub(crate) fn apply(messages: &mut Vec<Message>, step: MaskStep) -> MaskStats {
    let mut stats = MaskStats::default();
    let Some(cutoff) = hot_window_start(messages, step.hot_tokens) else {
        return stats;
    };
    stats.dropped_reasoning = drop_cold_reasoning(messages, cutoff);
    fold_results(messages, cutoff, step.level, &mut stats);
    if step.level >= MaskLevel::DropCompletedBatches {
        // 先折叠再丢弃：丢弃只处理"什么都留不下"的整批，折叠负责给其余留索引
        stats.dropped_batches = drop_completed_batches(messages, cutoff);
    }
    stats
}

/// 丢掉 `[0, cutoff)` 里所有 reasoning 草稿，返回丢掉的块数。
///
/// 草稿只在「正在想」的那一轮有意义：模型每轮重新推理，历史草稿既不能当事实
/// （它可能夹带被推翻的猜测和伪工具调用），也不该占预算。热区之外一律丢
fn drop_cold_reasoning(messages: &mut [Message], cutoff: usize) -> usize {
    let mut dropped = 0usize;
    for message in &mut messages[..cutoff] {
        let before = message.content.len();
        message
            .content
            .retain(|block| !matches!(block, ContentBlock::Thinking { .. }));
        dropped += before - message.content.len();
    }
    dropped
}

/// 把 `[0, cutoff)` 里的工具结果正文换成一行指路
fn fold_results(messages: &mut [Message], cutoff: usize, level: MaskLevel, stats: &mut MaskStats) {
    for message in &mut messages[..cutoff] {
        for block in &mut message.content {
            let ContentBlock::ToolResult {
                content,
                is_error,
                artifact,
                ..
            } = block
            else {
                continue;
            };
            if *is_error {
                continue;
            }
            let size: usize = content
                .iter()
                .map(|sub| match sub {
                    ContentBlock::Text { text } => text.len(),
                    _ => 0,
                })
                .sum();
            if size == 0 {
                continue;
            }
            // M1 只处理大结果；M2 起不论大小都折叠
            if level < MaskLevel::AllResults && size < MIN_DEMOTE_BYTES {
                continue;
            }
            let note = match artifact {
                Some(artifact) => format!(
                    "[工具结果已折叠：{size} 字节。{}；需要时用 history_search 取回原文]",
                    artifact.model_reference()
                ),
                None => format!(
                    "[工具结果已折叠：{size} 字节。原文仍在会话历史里，需要时用 history_search 取回]"
                ),
            };
            *content = vec![ContentBlock::Text { text: note }];
            stats.folded_blocks += 1;
            stats.folded_bytes += size;
        }
    }
}

/// 丢弃冷区里「已完成 + 已被后续同参数调用取代」的工具批，返回丢弃的批数。
///
/// 三条同时满足才丢（保守优先——「做过什么」的事实不能被误删）：
/// 1. 批内每个 `ToolUse` 都有对应的 `ToolResult`（没有悬空调用）；
/// 2. 批内没有错误结果（错误是证据，留着）；
/// 3. 之后还有同工具同参数的调用（结果已被重新拿到，旧的那份没有信息增量）。
fn drop_completed_batches(messages: &mut Vec<Message>, cutoff: usize) -> usize {
    let batches = collect_batches(messages);
    let mut dropped = 0usize;
    let mut remove: BTreeSet<usize> = BTreeSet::new();

    for (ids, batch) in &batches {
        // 批尾进热区就不动：热区是最近对话，连续性优先
        if batch.last >= cutoff {
            continue;
        }
        if ids.iter().any(|id| !has_result(messages, id, batch.last)) {
            continue;
        }
        if ids
            .iter()
            .any(|id| results_for(messages, id, batch.last).any(is_error_result))
        {
            continue;
        }
        let superseded = ids.iter().all(|id| match signature_of(&batches, id) {
            Some((name, input)) => later_call_exists(messages, batch.last, &name, &input),
            None => false,
        });
        if !superseded {
            continue;
        }

        // 助手消息可能同时带正文：有正文就只摘掉工具块，没正文才整条删
        remove.extend(batch.results.iter().copied());
        let has_text = messages[batch.assistant]
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::Text { text } if !text.trim().is_empty()));
        if has_text {
            messages[batch.assistant]
                .content
                .retain(|block| !matches!(block, ContentBlock::ToolUse { .. }));
        } else {
            remove.insert(batch.assistant);
        }
        dropped += 1;
    }

    if !remove.is_empty() {
        let mut index = 0usize;
        messages.retain(|_| {
            let keep = !remove.contains(&index);
            index += 1;
            keep
        });
    }
    dropped
}

/// 一个工具批：助手消息位置 + 覆盖的消息范围 + 其中的调用 id
struct ToolBatch {
    assistant: usize,
    /// 批内最后一条消息的下标（含）
    last: usize,
    /// 紧随其后的工具结果消息下标
    results: Vec<usize>,
    /// 批的签名（单调用批才有：工具名 + 规范化入参），用于判断"是否被取代"
    signature: Option<(String, String)>,
}

/// 收集所有工具批（助手消息的 `ToolUse` + 紧随其结果消息）
fn collect_batches(messages: &[Message]) -> Vec<(Vec<String>, ToolBatch)> {
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < messages.len() {
        let uses: Vec<_> = messages[index]
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, input } => {
                    Some((id.clone(), name.clone(), input.clone()))
                }
                _ => None,
            })
            .collect();
        if uses.is_empty() {
            index += 1;
            continue;
        }
        let assistant = index;
        let mut results = Vec::new();
        let mut last = index;
        let mut cursor = index + 1;
        while cursor < messages.len()
            && messages[cursor].kind == MessageKind::ToolResult
            && messages[cursor]
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
        {
            results.push(cursor);
            last = cursor;
            cursor += 1;
        }
        let ids: Vec<String> = uses.iter().map(|(id, _, _)| id.clone()).collect();
        let signature = match uses.as_slice() {
            [(_, name, input)] => Some((name.clone(), canonical_input(input))),
            _ => None,
        };
        out.push((
            ids,
            ToolBatch {
                assistant,
                last,
                results,
                signature,
            },
        ));
        index = cursor;
    }
    out
}

/// 某个调用 id 所属批的签名（批量调用的批没有签名，视为"不可判定是否被取代"）
fn signature_of(batches: &[(Vec<String>, ToolBatch)], id: &str) -> Option<(String, String)> {
    batches
        .iter()
        .find(|(ids, _)| ids.iter().any(|call| call == id))
        .and_then(|(_, batch)| batch.signature.clone())
}

fn canonical_input(input: &serde_json::Value) -> String {
    serde_json::to_string(input).unwrap_or_default()
}

fn is_error_result(block: &ContentBlock) -> bool {
    matches!(block, ContentBlock::ToolResult { is_error: true, .. })
}

fn has_result(messages: &[Message], id: &str, up_to: usize) -> bool {
    results_for(messages, id, up_to).next().is_some()
}

fn results_for<'a>(
    messages: &'a [Message],
    id: &str,
    up_to: usize,
) -> impl Iterator<Item = &'a ContentBlock> + 'a {
    let id = id.to_string();
    messages[..=up_to]
        .iter()
        .flat_map(|message| message.content.iter())
        .filter(move |block| {
            matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if *tool_use_id == id)
        })
}

/// `after` 之后是否还有同工具同参数的调用（说明这一批的结果已被重新拿到）
fn later_call_exists(messages: &[Message], after: usize, name: &str, input: &str) -> bool {
    messages[after + 1..].iter().any(|message| {
        message.content.iter().any(|block| match block {
            ContentBlock::ToolUse {
                name: call_name,
                input: call_input,
                ..
            } => call_name == name && canonical_input(call_input) == input,
            _ => false,
        })
    })
}

/// 热区起点：从尾部往回累计 token，超过 `hot_tokens` 的那条消息之下都算冷区。
/// 整段历史都在热区里时返回 None（什么都不动）
fn hot_window_start(messages: &[Message], hot_tokens: u32) -> Option<usize> {
    let mut used = 0u32;
    for index in (0..messages.len()).rev() {
        used += super::usage::estimate_tokens(&messages[index..index + 1]);
        if used > hot_tokens {
            return Some(index);
        }
    }
    None
}

/// 级别名（日志与测试用）
pub(crate) fn level_name(level: MaskLevel) -> &'static str {
    match level {
        MaskLevel::LargeResults => "M1",
        MaskLevel::AllResults => "M2",
        MaskLevel::DropCompletedBatches => "M3",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wem_protocol::message::MessageSender;

    fn tool_result(id: &str, text: &str, is_error: bool) -> Message {
        Message::from_parts(
            MessageSender::new(MessageSender::TOOL),
            MessageKind::ToolResult,
            vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: vec![ContentBlock::Text {
                    text: text.to_string(),
                }],
                is_error,
                artifact: None,
            }],
        )
    }

    fn read_call(id: &str, path: &str) -> Message {
        Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "file_read".into(),
                input: json!({"path": path}),
            }],
        )
    }

    fn text_of(message: &Message) -> String {
        let mut out = String::new();
        for block in &message.content {
            match block {
                ContentBlock::ToolResult { content, .. } => {
                    for sub in content {
                        if let ContentBlock::Text { text } = sub {
                            out.push_str(text);
                        }
                    }
                }
                ContentBlock::Text { text } => out.push_str(text),
                _ => {}
            }
        }
        out
    }

    fn step(level: MaskLevel) -> MaskStep {
        MaskStep {
            hot_tokens: 1,
            level,
        }
    }

    /// M1 只折大结果：小结果留原文（一行指路比正文更贵）
    #[test]
    fn m1_folds_only_large_results() {
        let mut messages = vec![
            read_call("t1", "a.rs"),
            tool_result("t1", &"x".repeat(5_000), false),
            read_call("t2", "b.rs"),
            tool_result("t2", "ok", false),
            Message::user("继续"),
        ];
        let stats = apply(&mut messages, step(MaskLevel::LargeResults));

        assert_eq!(stats.folded_blocks, 1);
        assert!(text_of(&messages[1]).contains("history_search"));
        assert_eq!(text_of(&messages[3]), "ok", "小结果保持原文");
    }

    /// M2 把冷区所有工具结果都折成指路行
    #[test]
    fn m2_folds_every_result() {
        let mut messages = vec![
            read_call("t1", "a.rs"),
            tool_result("t1", "ok", false),
            Message::user("继续"),
        ];
        let stats = apply(&mut messages, step(MaskLevel::AllResults));

        assert_eq!(stats.folded_blocks, 1);
        assert!(text_of(&messages[1]).contains("工具结果已折叠"));
    }

    /// M3 丢弃「已完成 + 已被同参数调用取代」的整批：调用与结果一起删，
    /// 配对不破；没被取代的批留着。注意 M3 是累进的——它先按 M2 把冷区
    /// 结果折成指路行，所以这里断言的是「批在不在、配对完整」，不是原文
    #[test]
    fn m3_drops_only_superseded_batches() {
        let mut messages = vec![
            read_call("old", "a.rs"),
            tool_result("old", "旧内容", false),
            read_call("keep", "b.rs"),
            tool_result("keep", "要保留", false),
            read_call("new", "a.rs"),
            tool_result("new", "新内容", false),
            Message::user("继续"),
        ];
        let stats = apply(&mut messages, step(MaskLevel::DropCompletedBatches));

        assert_eq!(stats.dropped_batches, 1, "只有被取代的那一批该丢");
        let ids: Vec<String> = messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        assert!(
            !ids.contains(&"old".to_string()),
            "被丢弃批的调用也必须删掉: {ids:?}"
        );
        assert!(
            ids.contains(&"keep".to_string()),
            "没被取代的批必须留: {ids:?}"
        );
        assert!(ids.contains(&"new".to_string()), "最新的批必须留: {ids:?}");
        // 配对不变量：剩下的每个 ToolUse 都还能找到它的结果
        for id in &ids {
            let paired = messages.iter().any(|message| {
                message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == id))
            });
            assert!(paired, "{id} 的调用还在，结果却丢了");
        }
    }

    /// 错误结果所在的批不丢：错误是证据
    #[test]
    fn m3_keeps_error_batches() {
        let mut messages = vec![
            read_call("err", "a.rs"),
            tool_result("err", "error: boom", true),
            read_call("again", "a.rs"),
            tool_result("again", "ok", false),
            Message::user("继续"),
        ];
        let stats = apply(&mut messages, step(MaskLevel::DropCompletedBatches));

        assert_eq!(stats.dropped_batches, 0);
        let joined: String = messages.iter().map(text_of).collect();
        assert!(joined.contains("error: boom"), "{joined}");
    }

    /// 热区内的结果不动：最近对话的连续性最优先
    #[test]
    fn hot_window_is_never_touched() {
        let mut messages = vec![
            read_call("t1", "a.rs"),
            tool_result("t1", &"x".repeat(5_000), false),
        ];
        let stats = apply(
            &mut messages,
            MaskStep {
                hot_tokens: 100_000,
                level: MaskLevel::DropCompletedBatches,
            },
        );

        assert_eq!(stats.folded_blocks, 0);
        assert_eq!(stats.dropped_batches, 0);
        assert_eq!(text_of(&messages[1]).len(), 5_000);
    }

    /// 冷区里的 reasoning 草稿整块丢掉：草稿不是事实，且通常比正文还长
    #[test]
    fn cold_reasoning_is_dropped() {
        use wem_protocol::message::ContentBlock as Block;
        let assistant = Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![
                Block::Thinking {
                    text: "先看看 a.rs，再决定改哪一行".into(),
                    signature: None,
                },
                Block::Text {
                    text: "结论：a.rs 第 3 行多了个分号".into(),
                },
            ],
        );
        let mut messages = vec![assistant, Message::user("继续")];
        let stats = apply(&mut messages, step(MaskLevel::LargeResults));

        assert_eq!(stats.dropped_reasoning, 1);
        let kept: String = messages.iter().map(text_of).collect();
        assert!(!kept.contains("先看看 a.rs"), "草稿应被丢掉: {kept}");
        assert!(kept.contains("多了个分号"), "结论必须留: {kept}");
    }

    /// 热区里的 reasoning 保留：当前这轮的工具调用连续性靠它
    #[test]
    fn hot_reasoning_is_kept() {
        use wem_protocol::message::ContentBlock as Block;
        let assistant = Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![Block::Thinking {
                text: "还在想".into(),
                signature: None,
            }],
        );
        let mut messages = vec![assistant];
        let stats = apply(
            &mut messages,
            MaskStep {
                hot_tokens: 100_000,
                level: MaskLevel::LargeResults,
            },
        );

        assert_eq!(stats.dropped_reasoning, 0);
    }

    /// 折叠必须确定：同一份历史两次折叠逐字节相同（缓存前提）
    #[test]
    fn folding_is_deterministic() {
        let build = || {
            vec![
                read_call("t1", "a.rs"),
                tool_result("t1", &"y".repeat(4_000), false),
                Message::user("继续"),
            ]
        };
        let mut a = build();
        let mut b = build();
        apply(&mut a, step(MaskLevel::AllResults));
        apply(&mut b, step(MaskLevel::AllResults));
        assert_eq!(text_of(&a[1]), text_of(&b[1]));
    }

    /// 级别顺序即升级顺序：M1 < M2 < M3（升级链靠它判断"是否已达到"）
    #[test]
    fn levels_escalate_in_order() {
        assert!(MaskLevel::LargeResults < MaskLevel::AllResults);
        assert!(MaskLevel::AllResults < MaskLevel::DropCompletedBatches);
        assert_eq!(level_name(MaskLevel::DropCompletedBatches), "M3");
    }

    /// 助手消息里既有正文又有工具调用：只摘掉工具块，正文保留
    #[test]
    fn m3_keeps_assistant_text_when_dropping_batch() {
        let call_with_text = Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![
                ContentBlock::Text {
                    text: "先看看 a.rs".into(),
                },
                ContentBlock::ToolUse {
                    id: "old".into(),
                    name: "file_read".into(),
                    input: json!({"path": "a.rs"}),
                },
            ],
        );
        let mut messages = vec![
            call_with_text,
            tool_result("old", "旧内容", false),
            read_call("new", "a.rs"),
            tool_result("new", "新内容", false),
            Message::user("继续"),
        ];
        let stats = apply(&mut messages, step(MaskLevel::DropCompletedBatches));

        assert_eq!(stats.dropped_batches, 1);
        let joined: String = messages.iter().map(text_of).collect();
        assert!(
            joined.contains("先看看 a.rs"),
            "助手正文不能跟着丢: {joined}"
        );
        assert!(!joined.contains("旧内容"), "{joined}");
    }
}
