//! 验证 — 组装出口的产物质检
//!
//! 发给 LLM 前的最后一道关：无论历史如何（中断产生的孤儿 tool_use、历史
//! 遗留、未来 hook/记忆注入的副作用），输出给 provider 的 messages 必须
//! 合法。与「组装（assembly）/ 压缩（compaction）/ 计量（usage）」并列的一等职责。
//!
//! 作用于组装候选消息：预算约束只动 ToolResult 来源；随后修复
//! tool_use↔tool_result 配对，并删除修复后变空的消息。模型请求和
//! fork 上下文转交分别复用这两个清洗阶段。

use crate::agent::ledger::MessageKind;
use crate::vocabulary::{ContentBlock, ToolArtifactRef};

use crate::agent::ledger::LedgerMessage;

use crate::agent::tools::result::tool_message_budget;

/// 截断过长的 tool result（零成本；按字符计数、UTF-8 边界安全）
///
/// 额度是「一条消息能占多少」= 单条落盘阈值 × 消息里几条结果
/// （tool_message_budget，产出侧的批级落盘用同一个式子）：没超过单条阈值的结果
/// 在产出侧就该原样留着，这里也必须原样发出去；超过的在产出侧已经落盘、正文只剩
/// 预览。两处各拿一个数时出过矛盾——这里原先是按字节分档的 4k/8k/16k，
/// 20000–40000 字符那一段决定「不落盘」，到出口又被切掉，模型既拿不到全文也拿不到
/// 路径，只能再读一次同样的文件。
///
/// 预算按整个工具结果算（不是单个 Text 子块）——多个子块各自贴线会合计超标；
/// 一条消息里多个结果按条公平分配（见 fair_result_limits）。
/// 只截 Text 子块；Image 子块不截（大小防线在产出侧：read_file 50MB 闸门 +
/// 投影层缩放，见 read_file/image.rs 的 MAX_IMAGE_BYTES）。
fn constrain_tool_results(messages: &mut [LedgerMessage], context_budget: u32) {
    for message in messages
        .iter_mut()
        .filter(|message| message.kind() == MessageKind::ToolResult)
    {
        let lengths: Vec<usize> = message
            .content()
            .iter()
            .map(|block| match block {
                ContentBlock::ToolResult { content, .. } => content
                    .iter()
                    .map(|sub| match sub {
                        ContentBlock::Text { text } => text.chars().count(),
                        _ => 0,
                    })
                    .sum(),
                _ => 0,
            })
            .collect();
        let limit = tool_message_budget(context_budget, lengths.len());
        let limits = fair_result_limits(&lengths, limit);
        for (block, block_limit) in message.content_mut().iter_mut().zip(limits) {
            if let ContentBlock::ToolResult {
                content, artifact, ..
            } = block
            {
                truncate_result_content(content, block_limit, artifact.as_ref());
            }
        }
    }
}

/// 把整条 ToolResult 消息的预算（字符）公平分给每个调用结果。
///
/// 先给所有结果均分；短结果未用完的份额继续回流给超长结果。并行工具批次
/// 因此不会出现“第一个结果吞掉全部预算，后续结果只剩空正文”。
fn fair_result_limits(lengths: &[usize], total: usize) -> Vec<usize> {
    let mut remaining = total;
    let mut limits = vec![0; lengths.len()];
    let mut active: Vec<usize> = lengths
        .iter()
        .enumerate()
        .filter_map(|(index, length)| (*length > 0).then_some(index))
        .collect();

    while !active.is_empty() {
        let share = remaining / active.len();
        if share == 0 {
            for index in active.into_iter().take(remaining) {
                limits[index] = 1;
            }
            break;
        }
        let mut next = Vec::new();
        let mut consumed_short = false;
        for index in active {
            if lengths[index] <= share {
                limits[index] = lengths[index];
                remaining = remaining.saturating_sub(lengths[index]);
                consumed_short = true;
            } else {
                next.push(index);
            }
        }
        if !consumed_short {
            let mut extra = remaining % next.len();
            for index in next {
                limits[index] = share + usize::from(extra > 0);
                extra = extra.saturating_sub(1);
            }
            break;
        }
        active = next;
    }
    limits
}

fn truncate_result_content(
    content: &mut [ContentBlock],
    limit: usize,
    artifact: Option<&ToolArtifactRef>,
) {
    let mut used = 0usize;
    for sub in content.iter_mut() {
        let ContentBlock::Text { text } = sub else {
            continue;
        };
        let chars = text.chars().count();
        let remaining = limit.saturating_sub(used);
        if chars <= remaining {
            used += chars;
            continue;
        }
        let cut = text
            .char_indices()
            .nth(remaining)
            .map_or(text.len(), |(index, _)| index);
        text.truncate(cut);
        text.push_str(&truncation_note(chars, remaining, artifact));
        used = limit;
    }
}

/// 出口截断的说明：模型得知道这里少了一段、去哪儿接着读。只写「已截断」等于
/// 把这次工具调用的产出变成一份查不下去的残页。
fn truncation_note(original: usize, kept: usize, artifact: Option<&ToolArtifactRef>) -> String {
    match artifact {
        Some(artifact) => format!(
            "\n[truncated: kept {kept} of {original} chars; full output: {} ({} bytes)]",
            artifact.path, artifact.original_bytes
        ),
        // 正文本来就是落盘产物的一份副本（或落盘失败没留下 artifact）：
        // 全文没有第二处，只能按范围重取
        None => format!(
            "\n[truncated: kept {kept} of {original} chars; re-request a smaller range to see the rest]"
        ),
    }
}

/// 模型请求出口的统一清洗顺序：预算约束 → 工具配对 → 空消息清理。
pub(crate) fn sanitize_model_messages(
    messages: &mut Vec<LedgerMessage>,
    context_budget: u32,
    prompt: &dyn crate::agent::prompt_text::PromptText,
) {
    constrain_tool_results(messages, context_budget);
    normalize_tool_inputs(messages);
    ensure_tool_pairing(messages, prompt);
    messages.retain(|message| !message.content().is_empty());
}

/// fork/deferred agent 的上下文转交只需结构安全；额度由目标 Agent 自己应用。
pub(crate) fn sanitize_transferred_messages(
    messages: &mut Vec<LedgerMessage>,
    prompt: &dyn crate::agent::prompt_text::PromptText,
) {
    normalize_tool_inputs(messages);
    ensure_tool_pairing(messages, prompt);
    messages.retain(|message| !message.content().is_empty());
}

/// 工具调用历史必须能被下一轮原样重放。旧记录或异常输出里的非对象参数
/// 统一包进对象，并保留原值供模型判断，而不是把非法 JSON 形状发给 provider。
fn normalize_tool_inputs(messages: &mut [LedgerMessage]) {
    for block in messages
        .iter_mut()
        .flat_map(|message| message.content_mut().iter_mut())
    {
        let ContentBlock::ToolUse { input, .. } = block else {
            continue;
        };
        if !input.is_object() {
            *input = crate::agent::tools::args::into_object(std::mem::take(input));
        }
    }
}

/// 配对保证：无论历史如何，输出给 provider 的 messages 必须满足 Anthropic 的
/// 硬要求——每个 tool_result 都要出现在紧接它那条 tool_use 之后的消息里。
///
/// 两个方向都要做，而且是同一件事的两面：只做第一向会造出第二向的违规
/// （把 tool_use 删了、它的 tool_result 还留在原地 → 服务端 400：
/// tool_use_id found in tool_result blocks ... must have a corresponding
/// tool_use block in the previous message）。
/// - 方向一：assistant 里的 tool_use 若在下一条消息里没有对应结果 → 移除
///   （不伪造结果，只删「没有结果的调用」）
/// - 方向二：user 里的 tool_result 若在上一条消息里没有对应调用 → 换成一行
///   文本备注（直接删会让模型少看见一次工具结果，保留又会 400；备注是折中）
fn ensure_tool_pairing(
    messages: &mut [LedgerMessage],
    prompt: &dyn crate::agent::prompt_text::PromptText,
) {
    use std::collections::HashSet;

    // 方向一：孤儿 tool_use
    let mut i = 0;
    while i < messages.len() {
        if messages[i].kind() != MessageKind::Assistant {
            i += 1;
            continue;
        }
        // 下一条 user 消息里的 tool_result id 集合（owned，避免与 retain 的可变借用冲突）
        let covered: HashSet<String> = messages
            .get(i + 1)
            .map(|next| {
                next.content()
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        messages[i].content_mut().retain(|b| match b {
            ContentBlock::ToolUse { id, .. } => covered.contains(id),
            _ => true,
        });
        i += 1;
    }

    // 方向二：孤儿 tool_result（上一条消息里没有对应 tool_use）
    for i in 0..messages.len() {
        if messages[i].kind() != MessageKind::ToolResult {
            continue;
        }
        let available: HashSet<String> = if i == 0 {
            HashSet::new()
        } else {
            messages[i - 1]
                .content()
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect()
        };
        for block in messages[i].content_mut().iter_mut() {
            if let ContentBlock::ToolResult { tool_use_id, .. } = block
                && !available.contains(tool_use_id)
            {
                *block = ContentBlock::Text {
                    text: prompt.lost_result_placeholder(tool_use_id),
                };
            }
        }
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// 双向配对：被拆散的一对（中间夹了别的消息 / tool_use 被删）不能在输出里
    /// 留下「无主的 tool_result」——服务端 400 的原文就是
    /// tool_use_id found in tool_result blocks ... must have a corresponding
    /// tool_use block in the previous message。这条钉住两个方向
    #[test]
    fn pairing_drops_both_sides_of_a_broken_pair() {
        // assistant(tool_use A) → 【注入的 user 文本】→ user(tool_result A)
        // 中间夹了一条消息：A 的结果不再「紧接」它的调用
        let mut messages = vec![
            tool_use_msg(&["A"]),
            LedgerMessage::user("环境更新"),
            tool_result_msg(&["A"]),
        ];
        ensure_tool_pairing(&mut messages, &crate::tests::TestPrompt::default());
        assert!(
            !messages[0]
                .content()
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. })),
            "没有紧邻结果的 tool_use 要移除"
        );
        assert!(
            messages[2]
                .content()
                .iter()
                .all(|b| !matches!(b, ContentBlock::ToolResult { .. })),
            "失去调用的 tool_result 不能留在输出里（服务端会 400）"
        );
        assert!(
            messages[2]
                .content()
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { .. })),
            "换成一行业务备注，别让模型完全看不见这里发生过什么"
        );
    }

    /// 完好的一对原样保留（校验不该动正常历史）
    #[test]
    fn pairing_keeps_intact_pairs() {
        let mut messages = vec![tool_use_msg(&["A", "B"]), tool_result_msg(&["A", "B"])];
        ensure_tool_pairing(&mut messages, &crate::tests::TestPrompt::default());
        let uses = messages[0].content().len();
        let results = messages[1].content().len();
        assert_eq!((uses, results), (2, 2), "完好的一对不能被拆");
    }

    fn tool_use_msg(ids: &[&str]) -> LedgerMessage {
        LedgerMessage::assistant_blocks(
            crate::agent::ledger::MessageSender::new(
                crate::agent::ledger::MessageSender::ASSISTANT,
            ),
            ids.iter()
                .map(|id| ContentBlock::ToolUse {
                    id: id.to_string(),
                    name: "x".into(),
                    input: serde_json::json!({}),
                })
                .collect(),
        )
    }

    fn tool_result_msg(ids: &[&str]) -> LedgerMessage {
        tool_result_message(
            ids.iter()
                .map(|id| tool_result_block(id, "ok".into()))
                .collect(),
        )
    }

    /// 一条 ToolResult 消息：同一步的全部结果装在同一条里（并行批次）
    fn tool_result_message(blocks: Vec<ContentBlock>) -> LedgerMessage {
        LedgerMessage::tool_results(
            crate::agent::ledger::MessageSender::new(crate::agent::ledger::MessageSender::TOOL),
            blocks,
        )
    }

    /// 第 index 个结果的正文（截断说明与正文在同一块里）
    fn result_text(message: &LedgerMessage, index: usize) -> &str {
        let ContentBlock::ToolResult { content, .. } = &message.content()[index] else {
            panic!("应仍是 ToolResult");
        };
        let ContentBlock::Text { text } = &content[0] else {
            panic!("首块应是 Text");
        };
        text
    }

    fn tool_use_ids(msg: &LedgerMessage) -> Vec<&str> {
        msg.content()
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
        ensure_tool_pairing(&mut msgs, &crate::tests::TestPrompt::default());
        assert_eq!(tool_use_ids(&msgs[0]), vec!["t1"]);
    }

    #[test]
    fn tool_use_without_tool_result_message_removed() {
        // 下一条是纯文本 user（无 tool_result）→ 全部 tool_use 是孤儿
        let mut msgs = vec![tool_use_msg(&["t1"]), LedgerMessage::user("hi")];
        ensure_tool_pairing(&mut msgs, &crate::tests::TestPrompt::default());
        assert!(tool_use_ids(&msgs[0]).is_empty());
    }

    #[test]
    fn paired_tool_use_kept() {
        // 配对完整 → 原样保留
        let mut msgs = vec![tool_use_msg(&["t1", "t2"]), tool_result_msg(&["t1", "t2"])];
        ensure_tool_pairing(&mut msgs, &crate::tests::TestPrompt::default());
        assert_eq!(tool_use_ids(&msgs[0]), vec!["t1", "t2"]);
    }

    #[test]
    fn non_object_tool_inputs_are_made_replayable() {
        let mut messages = vec![
            tool_use_msg(&["null", "raw"]),
            tool_result_msg(&["null", "raw"]),
        ];
        for (block, input) in messages[0].content_mut().iter_mut().zip([
            serde_json::Value::Null,
            serde_json::Value::String(r#"{"files":"#.into()),
        ]) {
            let ContentBlock::ToolUse { input: slot, .. } = block else {
                panic!("expected tool use");
            };
            *slot = input;
        }

        sanitize_model_messages(&mut messages, 100_000, &crate::tests::TestPrompt::default());

        let inputs: Vec<&serde_json::Value> = messages[0]
            .content()
            .iter()
            .map(|block| {
                let ContentBlock::ToolUse { input, .. } = block else {
                    panic!("expected tool use");
                };
                input
            })
            .collect();
        assert_eq!(
            inputs,
            vec![
                &serde_json::json!({ "_raw_arguments": null }),
                &serde_json::json!({ "_raw_arguments": r#"{"files":"# }),
            ]
        );
    }

    /// 出口额度就是落盘阈值：200k 窗口下 30000 字的结果决定「不落盘」，出口
    /// 就必须一个字不切地发出去。20000–40000 这一段正是「决定保留、到出口又
    /// 被切掉」的地方——模型既没有全文也没有路径，只能把同一个文件再读一遍
    #[test]
    fn result_under_the_spill_threshold_ships_whole() {
        let text = "a".repeat(30_000);
        let mut messages = vec![tool_result_message(vec![tool_result_block(
            "t1",
            text.clone(),
        )])];

        constrain_tool_results(&mut messages, 200_000);

        assert_eq!(
            result_text(&messages[0], 0),
            text,
            "没超过落盘阈值的结果必须完整发出"
        );
    }

    /// 多个结果仍按条公平分配：32k 窗口下一条消息的额度是 20000 × 2 = 40000 字，
    /// 两个 30000 字结果平分，各得一半、都不为空，合计不超上限
    #[test]
    fn parallel_results_split_the_message_budget_evenly() {
        let mut messages = vec![tool_result_message(vec![
            tool_result_block("t1", "a".repeat(30_000)),
            tool_result_block("t2", "b".repeat(30_000)),
        ])];

        constrain_tool_results(&mut messages, 32_000);

        let note = "[truncated: kept 20000 of 30000 chars; \
                    re-request a smaller range to see the rest]";
        let mut kept_total = 0;
        for (index, fill) in [(0usize, 'a'), (1, 'b')] {
            let text = result_text(&messages[0], index);
            let body = text
                .strip_suffix(note)
                .unwrap_or_else(|| panic!("截断说明不对: {text}"))
                .strip_suffix('\n')
                .expect("说明前应是正文的换行");
            assert_eq!(body.chars().count(), 20_000, "40000 字额度两人平分");
            assert!(body.chars().all(|c| c == fill), "两份各是各的正文");
            kept_total += body.chars().count();
        }
        assert_eq!(kept_total, 40_000, "合计正好是这条消息的额度");
    }

    /// 一批各自正好贴着单条阈值的结果原样发出：消息额度是「单条阈值 × 条数」，
    /// 与产出侧的批级落盘同一个式子（tool_message_budget），所以留下来了就不会被
    /// 出口切开
    #[test]
    fn a_batch_at_the_single_result_limit_ships_whole() {
        const BATCH_WIDTH: usize = 8;
        // 200k 窗口的单条阈值是 40000 字：8 条贴线结果合计 320000 字
        let expected = "a".repeat(crate::agent::tools::result::spill_limit_chars(200_000));
        let mut messages = vec![tool_result_message(
            (0..BATCH_WIDTH)
                .map(|index| tool_result_block(&format!("t{index}"), expected.clone()))
                .collect(),
        )];

        constrain_tool_results(&mut messages, 200_000);

        for index in 0..BATCH_WIDTH {
            assert!(
                result_text(&messages[0], index) == expected,
                "{index} 号贴线结果必须在出口原样发出（没落盘的内容不许在这里被切）"
            );
        }
    }

    /// 批级落盘之后的形状（200k 窗口、8 条各 5 万字：批闸门把尾部两条压成预览）：
    /// 出口一个字符都不切——超额的正文在批闸门已经落盘并带上 artifact 引用，
    /// 这里再切就等于模型既丢了正文又拿不到完整路径
    #[test]
    fn exit_never_cuts_what_the_batch_gate_left() {
        let preview = "x".repeat(crate::agent::tools::result::SPILL_PREVIEW_CHARS);
        let mut blocks: Vec<ContentBlock> = (0..6)
            .map(|index| tool_result_block(&format!("t{index}"), "a".repeat(50_000)))
            .collect();
        blocks.extend((6..8).map(|index| tool_result_block(&format!("t{index}"), preview.clone())));
        let mut messages = vec![tool_result_message(blocks)];

        constrain_tool_results(&mut messages, 200_000);

        for (index, expected) in (0..6)
            .map(|_| "a".repeat(50_000))
            .chain((6..8).map(|_| preview.clone()))
            .enumerate()
        {
            assert!(
                result_text(&messages[0], index) == expected,
                "{index} 号结果被出口改了（批闸门已定案，出口不该再动）"
            );
        }
    }

    /// 已落盘的结果：正文是预览、全文在 artifact 里。出口既不截、也不丢引用，
    /// 投影后模型先看到全文路径——这正是「查了等于没查」的解药
    #[test]
    fn spilled_preview_ships_whole_and_keeps_its_artifact_reference() {
        let artifact = ToolArtifactRef {
            path: "/data/sessions/s/tools/out.txt".into(),
            original_bytes: 300_000,
        };
        let preview = format!(
            "{}\n\n[... truncated: original 300000 bytes / 100000 chars, preview 8000 bytes]",
            "x".repeat(crate::agent::tools::result::SPILL_PREVIEW_CHARS)
        );
        let result = ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: vec![ContentBlock::Text {
                text: preview.clone(),
            }],
            is_error: false,
            artifact: Some(artifact.clone()),
        };
        let mut messages = vec![tool_result_message(vec![result])];

        constrain_tool_results(&mut messages, 200_000);

        assert_eq!(
            result_text(&messages[0], 0),
            preview,
            "预览远小于出口额度，不该再被切"
        );
        let ContentBlock::ToolResult { artifact: kept, .. } = &messages[0].content()[0] else {
            panic!("应仍是 ToolResult");
        };
        assert_eq!(kept.as_ref(), Some(&artifact), "出口清洗不能丢全文引用");

        let projected = crate::agent::context::projection::project(&messages[0]);
        // 投影把全文路径插在该结果的子块最前面（模型先看到「全文在哪儿」）
        let ContentBlock::ToolResult { content, .. } = &projected.content[0] else {
            panic!("应仍是 ToolResult");
        };
        let ContentBlock::Text { text: head } = &content[0] else {
            panic!("投影首个子块应是全文引用");
        };
        assert_eq!(head, &artifact.model_reference());
    }

    /// 走到出口上限时，截断说明必须指向可续读的位置：有 artifact 给文件路径，
    /// 没有（正文本就来自落盘产物）就说按范围重取
    #[test]
    fn exit_truncation_points_at_a_resumable_location() {
        let artifact = ToolArtifactRef {
            path: "/data/sessions/s/tools/full.txt".into(),
            original_bytes: 900_000,
        };
        let with_artifact = ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: vec![ContentBlock::Text {
                text: "x".repeat(30_000),
            }],
            is_error: false,
            artifact: Some(artifact.clone()),
        };
        let mut messages = vec![
            tool_result_message(vec![with_artifact]),
            tool_result_message(vec![tool_result_block("t2", "y".repeat(30_000))]),
        ];

        constrain_tool_results(&mut messages, 32_000); // 出口额度落在下限 20000 字

        let with_path = result_text(&messages[0], 0);
        assert!(with_path.contains(&artifact.path), "{with_path}");
        let without_path = result_text(&messages[1], 0);
        assert!(without_path.contains("smaller range"), "{without_path}");
    }

    #[test]
    fn constrain_caps_long_text_and_marks() {
        // 超阈值截断并标注，Image 子块不动；只动 ToolResult 来源（按身份截断）
        let long_result = tool_result_message(vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: vec![
                ContentBlock::Text {
                    text: "a".repeat(30_000),
                },
                ContentBlock::Image {
                    path: "x.png".into(),
                },
            ],
            is_error: false,
            artifact: None,
        }]);
        // 用户消息带同体量的正文（历史遗留形态）→ 来源不是 ToolResult，不截
        let user_msg_with_result = LedgerMessage::user("a".repeat(30_000));
        let mut msgs = vec![long_result, user_msg_with_result];
        constrain_tool_results(&mut msgs, 32_000); // 出口额度 = 下限 20000 字
        let text = result_text(&msgs[0], 0);
        assert!(text.chars().count() < 30_000, "超长 Text 应被截断");
        assert!(text.contains("[truncated:"), "应标注截断");
        let ContentBlock::ToolResult { content, .. } = &msgs[0].content()[0] else {
            panic!("应仍是 ToolResult");
        };
        assert!(
            matches!(content[1], ContentBlock::Image { .. }),
            "Image 块不截"
        );
        let ContentBlock::Text { text } = &msgs[1].content()[0] else {
            panic!()
        };
        assert_eq!(text.chars().count(), 30_000, "User 来源的消息不截");
    }

    #[test]
    fn fair_budget_redistributes_unused_short_result_capacity() {
        assert_eq!(
            fair_result_limits(&[100, 10_000, 10_000], 6_000),
            vec![100, 2_950, 2_950]
        );
    }

    #[test]
    fn transferred_context_drops_unpaired_assistant_messages() {
        let mut messages = vec![LedgerMessage::user("keep"), tool_use_msg(&["orphan"])];

        sanitize_transferred_messages(&mut messages, &crate::tests::TestPrompt::default());

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text_content(), Some("keep"));
    }

    fn tool_result_block(tool_use_id: &str, text: String) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: tool_use_id.into(),
            content: vec![ContentBlock::Text { text }],
            is_error: false,
            artifact: None,
        }
    }
}
