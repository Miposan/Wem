//! 压缩 — LLM 摘要 + 压缩记录落账
//!
//! 行动前组装时预判触发：
//! 摘要作为一条 Compact 消息追加（历史永不改写，账本只记「取代到哪一条」），
//! 会话派生视图刷新为「摘要 + 保留尾部」。配对不变量：压缩只落在
//! tool_use↔tool_result 配对完整的边界上（组装出口的配对保证在 validate.rs，
//! 与压缩解耦）

use tokio::time::{Duration, timeout};

use crate::agent::ledger::MessageKind;
use crate::vocabulary::ContentBlock;

use crate::agent::ledger::LedgerMessage;
use crate::vocabulary::ProviderMessage;

use super::unit::select_compact_split;
use crate::agent::context::ContextManager;
use crate::agent::context::fold::MessageFold;
use crate::agent::context::projection::project;
use crate::agent::ledger::PersistFn;
use crate::provider::Provider;

/// 摘要生成超时：LLM 网络调用可能长时间无响应，不能永久挂起——
/// 手动压缩（/compact）在调用链上 await 这个请求，挂起 = UI 永久卡住。
const COMPACT_SUMMARIZE_TIMEOUT: Duration = Duration::from_secs(120);

/// 一次摘要要复用的请求前缀（system + 工具定义）。
///
/// 缓存按 tools → system → messages 比对：少带一段，后面整段历史都按全价重算。
/// 组装现场正好手上有这两样，所以随请求一起递出去，不常驻在 ContextManager 上
#[derive(Clone)]
pub struct SummaryRequest {
    pub system: String,
    pub tools: Vec<crate::provider::ToolDef>,
    /// 保留尾部的消息条数 = 消息总数 − 被压缩的条数（范围由热区定）。
    /// 单位写进名字：这个数是消息条数，不是工作单元数
    pub keep_tail_messages: usize,
}

/// LLM 摘要（生成失败返回 Err 带原因；历史保持原样）
///
/// 拿不到前缀的入口（手动 /compact、超窗兜底）传 None：宁可那一次不命中缓存，
/// 也不为此常驻一份状态
pub(crate) async fn summarize(
    messages: &[LedgerMessage],
    prefix: Option<&SummaryRequest>,
    provider: &dyn Provider,
    keep_tail_messages: usize,
    prompt: &dyn crate::agent::prompt_text::PromptText,
) -> Result<MessageFold, String> {
    let (system, tools) = match prefix {
        Some(prefix) => (prefix.system.as_str(), prefix.tools.as_slice()),
        None => ("", &[][..]),
    };
    let Some((old_messages, retained_tail)) = select_compact_split(messages, keep_tail_messages)
    else {
        return Err("工作单元太少，无需压缩".to_string());
    };

    // 文件轨迹继承：上一版 checkpoint 里的 Files touched 行 + 本次窗口里的调用
    let checkpoint_at = old_messages
        .iter()
        .rposition(|message| message.kind() == MessageKind::Compact);
    let files = checkpoint_at
        .map(|at| {
            merge_file_paths(
                &extract_checkpoint_paths(&old_messages[at], prompt.files_touched_marker()),
                &extract_file_paths(&old_messages[(at + 1)..]),
            )
        })
        .unwrap_or_else(|| extract_file_paths(old_messages));
    // 摘要请求 = 真实请求的前缀 + 末尾一条指令：工具、system、历史都与正常请求
    // 逐字节一致，缓存才命中（否则整份历史按全价重算）。这条指令是唯一的新输入
    let instruction = prompt.summary_request(&files);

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
    // 被取代的条数 = 快照里进入摘要的那一段；尾部原样留在视图里，不复制内容
    Ok(MessageFold::new(
        prompt.earlier_summary(&summary),
        messages.len() - retained_tail.len(),
        messages.len(),
    ))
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
    let messages: Vec<LedgerMessage> = cm.messages().to_vec();
    // 自动压缩的范围由热区定（随请求带过来）；手动 /compact 没有范围，退回策略值
    let keep_tail_messages = prefix
        .map(|prefix| prefix.keep_tail_messages)
        .unwrap_or_else(|| cm.policy().compact_keep_tail);
    let fold = summarize(
        &messages,
        prefix,
        provider,
        keep_tail_messages,
        cm.prompt().as_ref(),
    )
    .await?;
    // 摘要期间 cm 被独占借用，视图长度不可能变化：过期（判据在 apply_compact
    // 一处判）在这里必然不成立，故不设分支——过期就该在写账本之前被拦下，
    // 而不是写完再报错
    let applied = cm.apply_compact(fold, persist)?;
    debug_assert!(applied, "同步压缩独占 ContextManager，摘要期间视图不会变短");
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

/// patch 涉及的目标文件清单（按出现序去重）。只认文件操作头、不校验
/// hunks——摘要里的「动过哪些文件」是既成事实，patch 是否合法可执行与
/// 事实记录无关
fn patch_targets(patch: &str) -> Vec<String> {
    const HEADERS: [&str; 3] = ["*** Update File:", "*** Add File:", "*** Delete File:"];
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in patch.lines() {
        let trimmed = line.trim_start();
        let Some(path) = HEADERS
            .into_iter()
            .find_map(|header| trimmed.strip_prefix(header))
        else {
            continue;
        };
        let path = path.trim().to_string();
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

/// 从消息段提取工具调用涉及的文件路径（去重排序；供摘要的 Files touched 段）
/// apply_patch 的目标在 patch 文本里（input 无 path 字段），单独扫头部
fn extract_file_paths(messages: &[LedgerMessage]) -> String {
    use std::collections::BTreeSet;
    let mut paths = BTreeSet::new();
    for msg in messages {
        for block in msg.content() {
            if let ContentBlock::ToolUse { name, input, .. } = block {
                if name == "apply_patch" {
                    if let Some(patch) = input.get("patch").and_then(|v| v.as_str()) {
                        paths.extend(patch_targets(patch));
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

/// 从上一版 checkpoint 的「动过的文件」行继承文件轨迹（标记由文案给出）
fn extract_checkpoint_paths(message: &LedgerMessage, marker: &str) -> String {
    let Some(text) = message.text_content() else {
        return String::new();
    };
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
    use crate::agent::ledger::MessageSender;
    use serde_json::json;

    /// 目标清单只认文件操作头：三种头都收、按出现序去重、正文里的
    /// *** 行不误判、非法 patch（无 hunks）照样能提出事实
    #[test]
    fn patch_targets_lists_file_headers_only() {
        let patch = "*** Begin Patch\n\
*** Update File: a.rs\n\
 -old\n\
 +new\n\
*** Add File: b.rs\n\
content\n\
*** Delete File: a.rs\n\
*** End Patch";
        assert_eq!(
            patch_targets(patch),
            vec!["a.rs", "b.rs"],
            "同文件去重且保序"
        );

        // 缺 Begin/End 头、Update 无 hunks（执行会拒绝）——事实提取不受影响
        assert_eq!(
            patch_targets("*** Update File: c.rs"),
            vec!["c.rs"],
            "不校验可执行性"
        );
        assert!(patch_targets("plain text\nno headers").is_empty());
    }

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
        use crate::agent::prompt_text::PromptText;
        let prompt = crate::tests::TestPrompt::default();
        let checkpoint = LedgerMessage::compact(
            MessageSender::new(MessageSender::USER),
            "<files-touched>old.rs, shared.rs",
        );
        let messages = [
            checkpoint,
            LedgerMessage::assistant_blocks(
                MessageSender::new(MessageSender::ASSISTANT),
                vec![ContentBlock::ToolUse {
                    id: "t".into(),
                    name: "read_file".into(),
                    input: json!({"path": "new.rs"}),
                }],
            ),
        ];

        let at = messages
            .iter()
            .rposition(|message| message.kind() == MessageKind::Compact)
            .unwrap();
        let merged = merge_file_paths(
            &extract_checkpoint_paths(&messages[at], prompt.files_touched_marker()),
            &extract_file_paths(&messages[(at + 1)..]),
        );

        assert_eq!(merged, "new.rs, old.rs, shared.rs");
    }

    /// 摘要请求的形状：system 原样、范围是热区之前的那一段、末尾一条指令带着
    /// 动过的文件；尾部不进摘要
    #[tokio::test]
    async fn summary_request_carries_prefix_range_and_files() {
        struct Capturing(std::sync::Mutex<Vec<(String, Vec<ProviderMessage>)>>);

        #[async_trait::async_trait]
        impl Provider for Capturing {
            async fn stream_generation(
                &self,
                _system: &str,
                _messages: &[ProviderMessage],
                _tools: &[crate::provider::ToolDef],
            ) -> Result<crate::provider::GenerationStream, crate::provider::ProviderError>
            {
                unreachable!("压缩不走流式生成");
            }

            async fn complete_generation(
                &self,
                system: &str,
                messages: &[ProviderMessage],
                _tools: &[crate::provider::ToolDef],
            ) -> Result<String, crate::provider::ProviderError> {
                self.0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((system.to_string(), messages.to_vec()));
                Ok("摘要".into())
            }
        }

        let provider = Capturing(std::sync::Mutex::new(Vec::new()));
        let mut cm = crate::agent::context::ContextManager::with_max(
            crate::agent::context::ContextPolicy::default(),
            1_000_000,
            std::sync::Arc::new(crate::tests::TestPrompt::default()),
            std::sync::Arc::new(crate::tests::TestProbe),
        );
        cm.set_messages(vec![
            LedgerMessage::user("问题：改 a.rs"),
            LedgerMessage::assistant_blocks(
                MessageSender::new(MessageSender::ASSISTANT),
                vec![ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "read_file".into(),
                    input: json!({ "path": "a.rs" }),
                }],
            ),
            LedgerMessage::tool_results(
                MessageSender::new(MessageSender::TOOL),
                vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: vec![ContentBlock::Text { text: "ok".into() }],
                    is_error: false,
                    artifact: None,
                }],
            ),
            LedgerMessage::user("TAIL-MARK 尾部不进摘要"),
        ]);
        let persist: PersistFn = std::sync::Arc::new(|_| Ok(()));
        cm.compact(
            &provider,
            &persist,
            Some(&SummaryRequest {
                system: "SYS".into(),
                tools: Vec::new(),
                keep_tail_messages: 1,
            }),
        )
        .await
        .expect("摘要成功");

        let seen = provider.0.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(seen.len(), 1, "一次压缩一次摘要调用");
        let (system, messages) = &seen[0];
        assert_eq!(system, "SYS", "system 原样传给摘要模型");
        assert_eq!(messages.len(), 4, "范围三条 + 末尾一条指令");
        assert_eq!(
            messages[3].role,
            crate::vocabulary::Role::User,
            "指令是一条 user 消息"
        );
        let texts: Vec<String> = messages
            .iter()
            .map(|message| {
                message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect();
        assert!(texts[0].contains("问题：改 a.rs"), "范围从第一条开始");
        assert!(
            texts[3].contains("a.rs"),
            "指令带着动过的文件: {}",
            texts[3]
        );
        assert!(
            texts.iter().all(|text| !text.contains("TAIL-MARK")),
            "尾部不进摘要"
        );
        drop(seen);
        assert_eq!(cm.messages().len(), 2, "摘要 + 保留的尾部");
        assert_eq!(cm.messages()[0].kind(), MessageKind::Compact);
    }
}
