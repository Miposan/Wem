//! 压缩 — LLM 摘要 + boundary 追加
//!
//! 行动前组装时预判触发：
//! 摘要作为 compact_boundary 事件追加（历史永不改写），会话派生视图刷新为
//! 「摘要 + 保留尾部」。配对不变量：boundary 只落在 tool_use↔tool_result 配对完整边界。
//! （组装出口的配对保证在 validate.rs，与压缩解耦）

use tokio::time::{Duration, timeout};

use wem_protocol::message::{ContentBlock, Message, MessageKind, ProviderMessage};

use super::ContextManager;
use super::unit::{select_compact_split, tail_token_target};
use crate::agent::provider::Provider;
use crate::agent::runtime::loop_runner::PersistFn;
use crate::agent::sessions::history::HistoryWrite;

/// 摘要生成超时：LLM 网络调用可能长时间无响应，不能永久挂起——
/// 手动压缩（/compact）在调用链上 await 这个请求，挂起 = UI 永久卡住。
const COMPACT_SUMMARIZE_TIMEOUT: Duration = Duration::from_secs(120);

/// 压缩结果：摘要消息 + 保留尾部 + 快照基准长度（调用方组装派生视图）。
/// base_len = 摘要所基于的消息数；应用时 base_len 之后新增的消息原样保留
/// （后台压缩与执行重叠进行，见 Session::apply_compact）
#[derive(Debug, Clone)]
pub(crate) struct CompactOutcome {
    pub summary: Message,
    pub retained_tail: Vec<Message>,
    pub base_len: usize,
}

/// LLM 摘要（生成失败返回 Err 带原因；历史保持原样）
pub(crate) async fn summarize(
    messages: &[Message],
    system: &str,
    provider: &dyn Provider,
    keep_tail: usize,
    context_budget: u32,
) -> Result<CompactOutcome, String> {
    let Some((old_messages, retained_tail)) =
        select_compact_split(messages, keep_tail, tail_token_target(context_budget))
    else {
        return Err("工作单元太少，无需压缩".to_string());
    };
    let retained_tail = retained_tail.to_vec();

    // 增量压缩：上一版 checkpoint 之前的历史不再重复进入摘要。
    let checkpoint_at = old_messages
        .iter()
        .rposition(|message| message.kind == MessageKind::Compact);
    let summary_source = incremental_summary_source(old_messages);
    let summary_text = summary_input(summary_source);
    let files = checkpoint_at
        .map(|at| {
            merge_file_paths(
                &extract_checkpoint_paths(&old_messages[at]),
                &extract_file_paths(&old_messages[(at + 1)..]),
            )
        })
        .unwrap_or_else(|| extract_file_paths(old_messages));
    // 结构化 checkpoint（对齐 Pi：给「下一个接手的 LLM」用，固定节结构
    // 保证压缩产出可预期；二次压缩走同一格式自然形成增量更新）
    let summary_prompt = vec![ProviderMessage::user(format!(
        concat!(
            "The input contains either a full conversation or a previous structured checkpoint followed by new work.

",
            "Assistant reasoning drafts are deliberately omitted from the input: summarize stated conclusions, tool calls and their results. Do not reconstruct or restate step-by-step reasoning, and never write tool-call markup into the summary.

",
            "Create a structured context checkpoint summary that another LLM will use to continue the work.

",
            "Use this EXACT format:

",
            "## Goal
[What the user is trying to accomplish]

",
            "## Constraints & Preferences
- [Constraints/preferences/requirements from user, or (none)]

",
            "## Progress
### Done
- [x] [Completed tasks/changes]
### In Progress
- [ ] [Current work]
### Blocked
- [Issues preventing progress, or (none)]

",
            "## Key Decisions
- **[Decision]**: [Brief rationale]

",
            "## Next Steps
1. [Ordered list of what should happen next]

",
            "## Critical Context
- [Data, examples, file paths, error messages needed to continue]

",
            "Files touched in this conversation: {files}

",
            "Update the previous checkpoint when one is present: preserve still-valid goals and constraints, merge duplicate progress, move completed work to Done, and remove stale next steps. Keep each section concise. Preserve exact file paths, function names, and error messages. Reference artifacts by path instead of copying full output.

",
            "{summary_text}"
        ),
        files = files,
        summary_text = summary_text,
    ))];
    let summary = timeout(
        COMPACT_SUMMARIZE_TIMEOUT,
        provider.complete_generation(system, &summary_prompt),
    )
    .await
    .map_err(|_| format!("摘要生成超时（{}s）", COMPACT_SUMMARIZE_TIMEOUT.as_secs()))?
    .map_err(|e| format!("摘要生成失败: {e}"))?;
    // 自检：摘要仍是模型的二次生成物，仍可能把调用当成正文写出来。
    // 不改写——静默改写会让「摘要说了什么」与账本记了什么脱节，
    // 留一条可追踪的告警，让这类残渣下次出现时能被看见
    if let Some(marker) = pseudo_call_marker(&summary) {
        tracing::warn!(
            marker,
            summary_chars = summary.chars().count(),
            "压缩摘要里出现伪工具调用标记（保留原文）"
        );
    }
    let summary_msg = Message::user(format!("[Summary of earlier conversation: {summary}]"));

    Ok(CompactOutcome {
        summary: summary_msg,
        retained_tail,
        base_len: messages.len(),
    })
}

/// 压缩入口：摘要 → 追加 boundary 事件（账本）→ 折叠管理器自己的内存上下文。
/// 失败返回 Err（上下文与账本保持原样）：自动压缩调用方忽略（下轮再试），
/// 手动压缩（/compact）把原因展示给用户。
pub(crate) async fn compact(
    cm: &mut ContextManager,
    provider: &dyn Provider,
    persist: &PersistFn,
) -> Result<(), String> {
    // 手动/硬线压缩也会改写 MessageView；先推进代际，迟到的后台结果不得再落地。
    cm.invalidate_compact();
    let messages: Vec<Message> = cm.messages().to_vec();
    let keep_tail = cm.policy().compact_keep_tail;
    let context_budget = cm.context_budget();
    let outcome = summarize(&messages, "", provider, keep_tail, context_budget).await?;
    if outcome.base_len > cm.messages().len() {
        return Err("压缩结果已过期（上下文与快照不一致）".to_string());
    }
    persist(HistoryWrite::Compact {
        summary: outcome.summary.clone(),
        retained_tail: outcome.retained_tail.clone(),
        base_len: outcome.base_len,
    })?;
    if !cm.apply_compact_to_messages(&outcome) {
        return Err("压缩结果在写入账本后失效".to_string());
    }
    Ok(())
}

// ─── 摘要产物自检 ──────────────────────────────────────────────

/// 摘要里不该出现的伪工具调用标记。
///
/// 依据：历史 6 条压缩摘要里有 5 条把模型写在草稿里的调用搬了进来
/// （<｜｜DSML｜｜invoke name="file_read">、<parameter name=…> 这类）。残渣
/// 一旦进了上下文，就变成下一个模型眼里的「真实调用记录」。这里只负责发现，
/// 不改写摘要——改写会让摘要与账本脱节
const PSEUDO_CALL_MARKERS: &[&str] = &[
    "｜｜DSML｜｜",
    "<parameter",
    "<invoke",
    "</invoke",
    "<antml:",
    "<function_call",
];

/// 命中第一个伪调用标记（无命中返回 None）
fn pseudo_call_marker(text: &str) -> Option<&'static str> {
    PSEUDO_CALL_MARKERS
        .iter()
        .copied()
        .find(|marker| text.contains(marker))
}

/// 摘要输入：把被压缩的那段历史拍平成文本。
///
/// **工具调用与结果必须进去**——「做过什么」的事实几乎都在工具轮里，而
/// `Message::text_content` 只认第一个 Text 块：只取 Text 的话整段工具历史
/// 从摘要输入里消失，摘要因此偏薄，压缩后模型不知道改过哪些文件、跑过什么
/// 命令，只能重读重跑。单块截断只为控制摘要请求自身的体积
///
/// thinking 块不进——它是模型的草稿而不是事实：草稿里会夹带模型自己写出来的
/// 伪工具调用（历史压缩摘要里出现过 <｜｜DSML｜｜invoke name="file_read"> 与
/// <parameter name=…> 这类残渣，而全部真实 text 块 1630 条里一条都没有），
/// 也会夹带后来被推翻的猜测。把这些当「发生过的事」喂回模型，等于给后续推理
/// 立了假先例。结论以 text 落地、事实以 tool_call / tool_result 落地，
/// 跳过草稿不损失可用信息
fn summary_input(messages: &[Message]) -> String {
    /// 单块进摘要的字符上限
    const PER_BLOCK_CHARS: usize = 1_200;

    fn clip(s: &str) -> String {
        if s.chars().count() <= PER_BLOCK_CHARS {
            return s.to_string();
        }
        let head: String = s.chars().take(PER_BLOCK_CHARS).collect();
        format!("{head}…（截断）")
    }

    let mut out = String::new();
    for m in messages {
        let role = match m.kind {
            MessageKind::Assistant => "assistant",
            _ => "user",
        };
        for b in &m.content {
            match b {
                ContentBlock::Text { text } => {
                    out.push_str(&format!("{role}: {}\n", clip(text)));
                }
                // 推理草稿整体跳过（理由见函数文档）：它既可能夹带伪工具调用，
                // 也可能夹带被推翻的猜测，两种都会污染摘要
                ContentBlock::Thinking { .. } => {}
                ContentBlock::ToolUse { name, input, .. } => {
                    out.push_str(&format!("tool_call {name}: {}\n", clip(&input.to_string())));
                }
                ContentBlock::ToolResult {
                    content,
                    is_error,
                    artifact,
                    ..
                } => {
                    let tag = if *is_error {
                        "tool_error"
                    } else {
                        "tool_result"
                    };
                    for sub in content {
                        match sub {
                            ContentBlock::Text { text } => {
                                out.push_str(&format!("{tag}: {}\n", clip(text)));
                            }
                            ContentBlock::Image { path } => {
                                out.push_str(&format!("{tag}: [图片 {path}]\n"));
                            }
                            _ => {}
                        }
                    }
                    if let Some(artifact) = artifact {
                        out.push_str(&format!("{tag}: {}\n", artifact.model_reference()));
                    }
                }
                ContentBlock::Image { path } => {
                    out.push_str(&format!("{role}: [图片 {path}]\n"));
                }
            }
        }
    }
    out
}

/// 从消息段提取工具调用涉及的文件路径（去重排序；供摘要的 Files touched 段）
/// apply_patch 的目标在 patch 文本里（input 无 path 字段），走 apply_patch
/// 模块自己的头部解析——格式权威只此一家，不在这里重写
fn extract_file_paths(messages: &[Message]) -> String {
    use std::collections::BTreeSet;
    let mut paths = BTreeSet::new();
    for msg in messages {
        for block in &msg.content {
            if let ContentBlock::ToolUse { name, input, .. } = block {
                if name == "apply_patch" {
                    if let Some(patch) = input.get("patch").and_then(|v| v.as_str()) {
                        paths.extend(crate::agent::tools::apply_patch::patch_targets(patch));
                    }
                } else if let Some(p) = input.get("path").and_then(|v| v.as_str()) {
                    paths.insert(p.to_string());
                }
            }
        }
    }
    if paths.is_empty() {
        return "(none)".to_string();
    }
    paths.into_iter().collect::<Vec<_>>().join(", ")
}

/// 从上一版 checkpoint 的 “Files touched” 行继承文件轨迹。
fn extract_checkpoint_paths(message: &Message) -> String {
    let Some(text) = message.text_content() else {
        return String::new();
    };
    let marker = "Files touched in this conversation: ";
    let Some(start) = text.find(marker) else {
        return String::new();
    };
    text[start + marker.len()..]
        .lines()
        .next()
        .unwrap_or_default()
        .trim_matches(|c| c == ']' || c == '.')
        .trim()
        .to_string()
}

fn incremental_summary_source(messages: &[Message]) -> &[Message] {
    let checkpoint_at = messages
        .iter()
        .rposition(|message| message.kind == MessageKind::Compact);
    checkpoint_at.map(|at| &messages[at..]).unwrap_or(messages)
}

fn merge_file_paths(previous: &str, next: &str) -> String {
    use std::collections::BTreeSet;

    let paths: BTreeSet<String> = previous
        .split(',')
        .chain(next.split(','))
        .map(str::trim)
        .filter(|path| !path.is_empty() && *path != "(none)")
        .map(str::to_string)
        .collect();
    if paths.is_empty() {
        "(none)".into()
    } else {
        paths.into_iter().collect::<Vec<_>>().join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wem_protocol::message::MessageSender;

    /// 摘要输入必须包含工具调用与结果：「做过什么」的事实几乎都在工具轮里，
    /// 而 Message::text_content 只认第一个 Text 块——只取 Text 的话整段工具
    /// 历史从摘要输入里消失，压缩后模型不知道改过哪些文件、跑过什么命令，
    /// 只能重读重跑
    #[test]
    fn summary_input_includes_tool_activity() {
        let msgs = vec![
            Message::user("读一下 a.rs 并改掉那行"),
            Message::from_parts(
                MessageSender::new(MessageSender::ASSISTANT),
                MessageKind::Assistant,
                vec![
                    ContentBlock::Thinking {
                        text: "先看看文件".into(),
                        signature: None,
                    },
                    ContentBlock::ToolUse {
                        id: "t1".into(),
                        name: "file_read".into(),
                        input: json!({"path": "a.rs"}),
                    },
                ],
            ),
            Message::from_parts(
                MessageSender::new(MessageSender::TOOL),
                MessageKind::ToolResult,
                vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: vec![ContentBlock::Text {
                        text: "  1\thello".into(),
                    }],
                    is_error: false,
                    artifact: None,
                }],
            ),
        ];
        let out = summary_input(&msgs);
        assert!(out.contains("读一下 a.rs"), "{out}");
        assert!(out.contains("tool_call file_read"), "{out}");
        assert!(out.contains("tool_result: "), "{out}");
        assert!(out.contains("hello"), "{out}");
    }

    /// thinking 不进摘要输入：模型会在草稿里写下伪工具调用（历史 6 条摘要里 5 条
    /// 含 <｜｜DSML｜｜invoke name="file_read"> 这类残渣），草稿不是事实，
    /// 喂回去会被后续模型当成「真的调用过」
    #[test]
    fn summary_input_excludes_reasoning_draft() {
        let msgs = vec![
            Message::user("把 a.rs 的报错修掉"),
            Message::from_parts(
                MessageSender::new(MessageSender::ASSISTANT),
                MessageKind::Assistant,
                vec![
                    ContentBlock::Thinking {
                        text: "先读文件。<｜｜DSML｜｜invoke name=\"file_read\">\
                               <parameter name=\"path\">a.rs</parameter>"
                            .into(),
                        signature: None,
                    },
                    ContentBlock::Text {
                        text: "已定位：a.rs 第 3 行多了个分号".into(),
                    },
                    ContentBlock::ToolUse {
                        id: "t1".into(),
                        name: "apply_patch".into(),
                        input: json!({ "patch": "*** Update File: a.rs" }),
                    },
                ],
            ),
            Message::from_parts(
                MessageSender::new(MessageSender::TOOL),
                MessageKind::ToolResult,
                vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: vec![ContentBlock::Text {
                        text: "1 succeeded, 0 failed".into(),
                    }],
                    is_error: false,
                    artifact: None,
                }],
            ),
        ];

        let out = summary_input(&msgs);
        assert!(
            !out.contains("DSML") && !out.contains("<parameter") && !out.contains("<invoke"),
            "草稿里的伪调用标记不能进摘要输入: {out}"
        );
        assert!(
            !out.contains("先读文件"),
            "thinking 草稿整体不进摘要输入: {out}"
        );
        assert!(
            out.contains("已定位：a.rs 第 3 行多了个分号"),
            "结论必须保留: {out}"
        );
        assert!(
            out.contains("tool_call apply_patch"),
            "真实调用必须保留: {out}"
        );
        assert!(out.contains("1 succeeded"), "真实结果必须保留: {out}");
    }

    /// 摘要产物里若仍残留伪调用标记，要被发现（只告警、不改写）
    #[test]
    fn pseudo_call_marker_flags_leaked_markup() {
        assert_eq!(
            pseudo_call_marker("做了什么 <｜｜DSML｜｜invoke name=\"file_read\"> 等等"),
            Some("｜｜DSML｜｜")
        );
        assert_eq!(
            pseudo_call_marker("a <parameter name=\"path\">x</parameter>"),
            Some("<parameter")
        );
        assert_eq!(
            pseudo_call_marker("## Goal\n- 修掉 a.rs 的报错\n## Progress\n- [x] 已改"),
            None,
            "干净摘要不该误报"
        );
    }

    #[test]
    fn incremental_summary_starts_from_previous_checkpoint() {
        let mut checkpoint = Message::user(
            "[Summary... Goal: old goal\nFiles touched in this conversation: old.rs]",
        );
        checkpoint.kind = MessageKind::Compact;
        let messages = [
            Message::user("ancient message that must not be resummarized"),
            checkpoint,
            Message::user("new constraint"),
        ];

        let source = incremental_summary_source(&messages);
        let output = summary_input(source);

        assert!(output.contains("old goal"), "{output}");
        assert!(output.contains("new constraint"), "{output}");
        assert!(
            !output.contains("ancient message"),
            "旧 checkpoint 之前的历史不应重复进入摘要: {output}"
        );
    }

    #[test]
    fn checkpoint_files_merge_with_new_tool_paths() {
        let mut checkpoint = Message::user("Files touched in this conversation: old.rs, shared.rs");
        checkpoint.kind = MessageKind::Compact;
        let messages = [
            checkpoint,
            Message::from_parts(
                MessageSender::new(MessageSender::ASSISTANT),
                MessageKind::Assistant,
                vec![ContentBlock::ToolUse {
                    id: "t".into(),
                    name: "file_read".into(),
                    input: json!({"path": "new.rs"}),
                }],
            ),
        ];

        let at = messages
            .iter()
            .rposition(|message| message.kind == MessageKind::Compact)
            .unwrap();
        let merged = merge_file_paths(
            &extract_checkpoint_paths(&messages[at]),
            &extract_file_paths(&messages[(at + 1)..]),
        );

        assert_eq!(merged, "new.rs, old.rs, shared.rs");
    }

    /// 单块过长要截断（摘要请求自身也可能超窗），但不整块丢
    #[test]
    fn summary_input_clips_huge_blocks() {
        let big = "x".repeat(5_000);
        let msgs = vec![Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::ToolUse {
                id: "t".into(),
                name: "shell_exec".into(),
                input: json!({ "command": big }),
            }],
        )];
        let out = summary_input(&msgs);
        assert!(out.contains("截断"), "超长块要明确标注被截断");
        assert!(out.chars().count() < 4_000, "截断后不该还是全量");
    }
}
