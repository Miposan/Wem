//! 压缩 — LLM 摘要 + 压缩记录落账
//!
//! 行动前组装时预判触发：
//! 摘要作为一条 Compact 消息追加（历史永不改写，账本只记「取代到哪一条」），
//! 会话派生视图刷新为「摘要 + 保留尾部」。配对不变量：压缩只落在
//! tool_use↔tool_result 配对完整的边界上（组装出口的配对保证在 validate.rs，
//! 与压缩解耦）

use tokio::time::{Duration, timeout};

use wem_protocol::agent::message::{ContentBlock, Message, MessageKind, ProviderMessage};

use super::unit::select_compact_split;
use crate::agent::context::ContextManager;
use crate::agent::context::message_view::MessageFold;
use crate::agent::context::projection::project;
use crate::agent::ledger::{HistoryWrite, PersistFn};
use crate::agent::provider::Provider;

/// 摘要生成超时：LLM 网络调用可能长时间无响应，不能永久挂起——
/// 手动压缩（/compact）在调用链上 await 这个请求，挂起 = UI 永久卡住。
const COMPACT_SUMMARIZE_TIMEOUT: Duration = Duration::from_secs(120);

/// 压缩结果：压缩消息（产物）+ 保留尾部条数 + 快照基准长度。
///
/// 尾部只记条数、不复制内容：应用时直接取「原视图里最后 keep_tail 条 +
/// base_len 之后新增的」——它们本来就是视图里的原始消息
#[derive(Debug, Clone)]
pub(crate) struct CompactOutcome {
    pub(crate) summary: Message,
    pub(crate) keep_tail: usize,
    pub(crate) base_len: usize,
}

impl CompactOutcome {
    /// 被这次压缩取代的条数：账本记的边界，也是视图折叠的起点
    pub(crate) fn replaced(&self) -> usize {
        self.base_len.saturating_sub(self.keep_tail)
    }

    /// 折进消息视图的形状：摘要记为 Compact 消息（下一次压缩靠这个 kind 认出
    /// 上一版 checkpoint），顶替快照里被取代的那段
    pub(crate) fn fold(&self) -> MessageFold {
        let mut summary = self.summary.clone();
        summary.kind = MessageKind::Compact;
        MessageFold {
            summary,
            replaced: self.replaced(),
            snapshot_len: self.base_len,
        }
    }
}

/// 一次摘要要复用的请求前缀（system + 工具定义）。
///
/// 缓存按 tools → system → messages 比对：少带一段，后面整段历史都按全价重算。
/// 组装现场正好手上有这两样，所以随请求一起递出去，不常驻在 ContextManager 上
#[derive(Clone)]
pub(crate) struct SummaryRequest {
    pub(crate) system: String,
    pub(crate) tools: Vec<crate::agent::provider::ToolDef>,
    /// 保留尾部条数 = 消息总数 − 被压缩的条数（范围由热区定）
    pub(crate) keep_tail: usize,
}

/// LLM 摘要（生成失败返回 Err 带原因；历史保持原样）
///
/// 拿不到前缀的入口（手动 /compact、超窗兜底）传 None：宁可那一次不命中缓存，
/// 也不为此常驻一份状态
pub(crate) async fn summarize(
    messages: &[Message],
    prefix: Option<&SummaryRequest>,
    provider: &dyn Provider,
    keep_tail: usize,
) -> Result<CompactOutcome, String> {
    let (system, tools) = match prefix {
        Some(prefix) => (prefix.system.as_str(), prefix.tools.as_slice()),
        None => ("", &[][..]),
    };
    let Some((old_messages, retained_tail)) = select_compact_split(messages, keep_tail) else {
        return Err("工作单元太少，无需压缩".to_string());
    };
    let retained_tail = retained_tail.to_vec();

    // 文件轨迹继承：上一版 checkpoint 里的 Files touched 行 + 本次窗口里的调用
    let checkpoint_at = old_messages
        .iter()
        .rposition(|message| message.kind == MessageKind::Compact);
    let files = checkpoint_at
        .map(|at| {
            merge_file_paths(
                &extract_checkpoint_paths(&old_messages[at]),
                &extract_file_paths(&old_messages[(at + 1)..]),
            )
        })
        .unwrap_or_else(|| extract_file_paths(old_messages));
    // 摘要请求 = 真实请求的前缀 + 末尾一条指令：工具、system、历史都与正常请求
    // 逐字节一致，缓存才命中（否则整份历史按全价重算）。这条指令是唯一的新输入
    let instruction = format!(
        concat!(
            "Summarize the conversation above into a structured context checkpoint that another LLM will use to continue the work. The conversation may already contain a previous checkpoint; update it.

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
            "Update the previous checkpoint when one is present: preserve still-valid goals and constraints, merge duplicate progress, move completed work to Done, and remove stale next steps. Keep each section concise. Preserve exact file paths, function names, and error messages. Reference artifacts by path instead of copying full output."
        ),
        files = files,
    );

    let mut prefix: Vec<ProviderMessage> = old_messages.iter().map(project).collect();
    prefix.push(ProviderMessage::user(instruction));
    let summary = timeout(
        COMPACT_SUMMARIZE_TIMEOUT,
        provider.complete_generation(system, &prefix, tools),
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
        keep_tail: retained_tail.len(),
        base_len: messages.len(),
    })
}

/// 压缩入口：摘要 → 落账（Compact 消息 + 取代边界）→ 折叠管理器自己的内存上下文。
/// 失败返回 Err（上下文与账本保持原样）：自动压缩调用方忽略（下轮再试），
/// 手动压缩（/compact）把原因展示给用户。
pub(crate) async fn compact(
    cm: &mut ContextManager,
    provider: &dyn Provider,
    persist: &PersistFn,
    prefix: Option<&SummaryRequest>,
) -> Result<(), String> {
    // 手动/同步压缩也会改写 MessageView；先推进代际，迟到的后台结果不得再落地。
    cm.invalidate_compact();
    let messages: Vec<Message> = cm.messages().to_vec();
    // 自动压缩的范围由热区定（随请求带过来）；手动 /compact 没有范围，退回策略值
    let keep_tail = prefix
        .map(|prefix| prefix.keep_tail)
        .unwrap_or_else(|| cm.policy().compact_keep_tail);
    let outcome = summarize(&messages, prefix, provider, keep_tail).await?;
    if outcome.base_len > cm.messages().len() {
        return Err("压缩结果已过期（上下文与快照不一致）".to_string());
    }
    persist(HistoryWrite::Compact {
        summary: outcome.summary.clone(),
        replaced_messages: outcome.replaced(),
    })?;
    if !cm.apply_compact_to_messages(outcome.fold()) {
        return Err("压缩结果在写入账本后失效".to_string());
    }
    Ok(())
}

// ─── 摘要产物自检 ──────────────────────────────────────────────

/// 摘要里不该出现的伪工具调用标记。
///
/// 依据：历史 6 条压缩摘要里有 5 条把模型写在草稿里的调用搬了进来
/// （<｜｜DSML｜｜invoke name="read_file">、<parameter name=…> 这类）。残渣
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
                        paths.extend(crate::agent::tools::builtin::apply_patch::patch_targets(
                            patch,
                        ));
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
    use wem_protocol::agent::message::MessageSender;

    /// 摘要输入必须包含工具调用与结果：「做过什么」的事实几乎都在工具轮里，
    /// 摘要产物里若仍残留伪调用标记，要被发现（只告警、不改写）
    #[test]
    fn pseudo_call_marker_flags_leaked_markup() {
        assert_eq!(
            pseudo_call_marker("做了什么 <｜｜DSML｜｜invoke name=\"read_file\"> 等等"),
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
                    name: "read_file".into(),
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
}
