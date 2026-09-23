//! 压缩 — LLM 摘要 + boundary 追加
//!
//! 行动前组装时预判触发：
//! 摘要作为 compact_boundary 事件追加（历史永不改写），会话派生视图刷新为
//! 「摘要 + 保留尾部」。配对不变量：boundary 只落在 tool_use↔tool_result 配对完整边界。
//! （组装出口的配对保证在 validate.rs，与压缩解耦）

use tokio::time::{Duration, timeout};

use wem_protocol::message::{ContentBlock, Message};

use super::ContextManager;
use crate::agent::runtime::loop_runner::PersistFn;
use crate::agent::provider::Provider;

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
    model: &str,
    keep_tail: usize,
) -> Result<CompactOutcome, String> {
    if messages.len() <= keep_tail {
        return Err("消息太少，无需压缩".to_string());
    }

    // 压缩边界对齐 tool 配对：保留的首条不能是 tool_result（孤儿 tool_result
    // 会触发 Anthropic/DeepSeek 端点 400 "tool use concurrency issues"）。
    // 向后跳过连续 tool_result，直到 assistant（配对起点）或纯文本 user。
    let mut split_point = messages.len().saturating_sub(keep_tail);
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
    // 文件操作史：从被压缩段提取工具调用里的文件路径（file_read/file_write/
    // apply_patch/grep/glob 的 path 参数），跨次压缩累计去重——多轮压缩后
    // 模型仍知道这个会话碰过哪些文件（Pi 的 CompactionDetails 继承语义）
    let files = extract_file_paths(&messages[..split_point]);
    // 结构化 checkpoint（对齐 Pi：给「下一个接手的 LLM」用，固定节结构
    // 保证压缩产出可预期；二次压缩走同一格式自然形成增量更新）
    let summary_prompt = vec![Message::user(format!(
        concat!(
            "The messages above are a conversation to summarize. ",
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
            "Keep each section concise. Preserve exact file paths, function names, and error messages.

",
            "{summary_text}"
        ),
        files = files,
        summary_text = summary_text,
    ))];
    let summary = timeout(
        COMPACT_SUMMARIZE_TIMEOUT,
        // 摘要调用不带会话覆盖：非流式路径不开思考（与 anthropic complete 的既定语义一致）
        provider.complete(system, &summary_prompt, 0.3, Some(model), None),
    )
    .await
    .map_err(|_| format!("摘要生成超时（{}s）", COMPACT_SUMMARIZE_TIMEOUT.as_secs()))?
    .map_err(|e| format!("摘要生成失败: {e}"))?;
    let summary_msg = Message::user(format!("[Summary of earlier conversation: {summary}]"));

    Ok(CompactOutcome { summary: summary_msg, retained_tail, base_len: messages.len() })
}

/// 压缩入口：摘要 → 追加 boundary 事件（账本）→ 折叠管理器自己的内存上下文。
/// 失败返回 Err（上下文与账本保持原样）：自动压缩调用方忽略（下轮再试），
/// 手动压缩（/compact）把原因展示给用户。
pub(crate) async fn compact(
    cm: &mut ContextManager,
    session_id: &str,
    actor: &str,
    provider: &dyn Provider,
    model: &str,
    persist: &PersistFn,
) -> Result<(), String> {
    let messages: Vec<Message> = cm.context().iter().map(|v| v.message.clone()).collect();
    let keep_tail = cm.policy().compact_keep_tail;
    let outcome = summarize(&messages, "", provider, model, keep_tail).await?;
    // 先折叠后落流（顺序对齐 pipeline 应用点：折叠被守卫拒绝时不留假账）。
    // 同步压缩 base_len 即当前长度，守卫必过。保留尾部随事件落流：
    // 账本顺序分不清「遮蔽」与「保留」，不带则重放丢尾部
    if !cm.apply_compact_to_context(&outcome) {
        return Err("压缩结果已过期（上下文与快照不一致）".to_string());
    }
    persist(session_id, actor, crate::agent::session::events::SessionEvent::CompactBoundary {
        agent_id: None,
        summary: outcome.summary.clone(),
        retained_tail: outcome.retained_tail.clone(),
    });
    Ok(())
}

/// 从消息段提取工具调用涉及的文件路径（去重排序；供摘要的 Files touched 段）
fn extract_file_paths(messages: &[Message]) -> String {
    use std::collections::BTreeSet;
    let mut paths = BTreeSet::new();
    for msg in messages {
        for block in &msg.content {
            if let ContentBlock::ToolUse { input, .. } = block
                && let Some(p) = input.get("path").and_then(|v| v.as_str()) {
                    paths.insert(p.to_string());
                }
        }
    }
    if paths.is_empty() {
        return "(none)".to_string();
    }
    paths.into_iter().collect::<Vec<_>>().join(", ")
}
