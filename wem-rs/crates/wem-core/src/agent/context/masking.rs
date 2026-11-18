//! 机械压缩：把热区之前的对话压成一条压缩消息（不调模型）
//!
//! 规则只有一条：**工具调用、工具输出、推理草稿全部丢弃，剩下的正文按来源
//! 打标签、依次拼成一条 compact 消息**。正文记录「谈了什么、得出了什么」，
//! 工具输出与思考是过程——过程占窗口的大头，去掉它，结论还在。
//!
//! 依据：SWE-bench 上直接遮蔽工具观察，成本约为一半，解决率与 LLM 摘要相当
//! （The Complexity Trap）。压缩的**范围**由热区决定：热区之前的内容全部进入
//! 压缩，热区边界就是范围边界，不需要另外计算。
//!
//! 摘要尾部报一句丢弃统计（几条工具输出、多少字节、几条错误、几段推理），
//! 让模型知道「这些不在上下文里，要细节就去检索」。原文不动账本、也不动
//! 历史：需要时用 history_search 检索。

use wem_protocol::message::{ContentBlock, Message, MessageKind};

/// 单条正文最多留多少字符：一条长回复不该把整份摘要挤满
const PER_MESSAGE_CHARS: usize = 600;

/// 整份摘要的字符预算：超了从最早的开始停（近处的对话更有用）
const TOTAL_CHARS: usize = 4_000;

/// 一次机械压缩的产物
pub(crate) struct FoldPlan {
    /// 压缩消息的正文：保留的对话正文（带来源标签）+ 丢弃统计
    pub(crate) digest: String,
    /// 被取代的条数：消息列表前 `replaced` 条进入压缩，之后的是尾部
    pub(crate) replaced: usize,
    /// 丢弃的正文总字节（日志与统计用）
    pub(crate) folded_bytes: usize,
}

/// 热区起点：从尾部往回累计 token，超过 `hot_tokens` 的位置。
/// 它之前的消息就是这次压缩的范围；整段历史都在热区里时返回 None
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

/// 把热区之前的对话压成一条摘要。
///
/// 范围边界不切开工具调用与其结果：边界落在结果上时向前让位，把整轮一起压掉。
/// 返回 None 表示这一段没有任何值得保留或需要交代的内容。
pub(crate) fn plan(messages: &[Message], hot_tokens: u32) -> Option<FoldPlan> {
    let mut cutoff = hot_window_start(messages, hot_tokens)?;
    while cutoff < messages.len() && messages[cutoff].kind == MessageKind::ToolResult {
        cutoff += 1;
    }
    if cutoff == 0 {
        return None;
    }

    // 先统计「丢了什么」：摘要尾部要交代，模型才知道去检索而不是以为没发生
    let mut dropped_bytes = 0usize;
    let mut dropped_results = 0usize;
    let mut dropped_errors = 0usize;
    let mut dropped_reasoning = 0usize;
    for message in &messages[..cutoff] {
        for block in &message.content {
            match block {
                ContentBlock::Thinking { .. } => dropped_reasoning += 1,
                ContentBlock::ToolResult {
                    content, is_error, ..
                } => {
                    dropped_results += 1;
                    dropped_bytes += content
                        .iter()
                        .map(|sub| match sub {
                            ContentBlock::Text { text } => text.len(),
                            _ => 0,
                        })
                        .sum::<usize>();
                    if *is_error {
                        dropped_errors += 1;
                    }
                }
                _ => {}
            }
        }
    }

    let mut digest = String::from(
        "更早的对话已压缩：工具调用、工具输出与推理草稿已移除，以下保留对话正文（按来源标注）。\
         原文可用 history_search 检索。\n",
    );
    let mut kept = 0usize;
    let mut clipped_messages = 0usize;
    for message in &messages[..cutoff] {
        let Some(text) = prose(message) else {
            continue;
        };
        let used = digest.chars().count();
        if used >= TOTAL_CHARS {
            clipped_messages += 1;
            continue;
        }
        let budget = PER_MESSAGE_CHARS.min(TOTAL_CHARS - used);
        digest.push_str(&format!(
            "\n[{}] {}\n",
            source_label(message.kind),
            clip(&text, budget)
        ));
        kept += 1;
    }

    // 尾部：丢了什么、留了什么。模型据此判断「要不要去检索原文」
    digest.push_str(&format!(
        "\n— 已移除 {dropped_results} 条工具输出（{dropped_bytes} 字节）、{dropped_reasoning} 段推理草稿"
    ));
    if dropped_errors > 0 {
        digest.push_str(&format!("，其中 {dropped_errors} 条是错误输出"));
    }
    digest.push_str(&format!("；保留 {kept} 条对话正文"));
    if clipped_messages > 0 {
        digest.push_str(&format!("（另有 {clipped_messages} 条超出预算未保留）"));
    }
    digest.push('。');

    if kept == 0 && dropped_results == 0 && dropped_reasoning == 0 {
        return None;
    }
    Some(FoldPlan {
        digest,
        replaced: cutoff,
        folded_bytes: dropped_bytes,
    })
}

/// 一条消息的「正文」：只取 Text 块（Thinking / ToolUse / ToolResult / Image
/// 都是过程或附件，不进来）；空白正文视为没有正文
fn prose(message: &Message) -> Option<String> {
    let text: String = message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then_some(text)
}

/// 来源标签：让模型知道那句话是谁说的（自己说的、用户说的、上一版摘要）
fn source_label(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::User => "user",
        MessageKind::Assistant => "assistant",
        MessageKind::Environment => "environment",
        MessageKind::Hook => "hook",
        MessageKind::Compact => "summary",
        MessageKind::SubAgent => "subagent",
        MessageKind::Notice => "notice",
        MessageKind::ToolResult => "tool",
    }
}

/// 按字符截断（不撕半宽字符），截断处补省略号
fn clip(text: &str, budget: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= budget {
        return text.to_string();
    }
    let mut out: String = text.chars().take(budget.saturating_sub(1)).collect();
    out.push('…');
    out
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

    /// 保留正文、打来源标签：用户说的与自己说的都在，顺序不乱
    #[test]
    fn digest_keeps_prose_with_source_labels() {
        let messages = vec![
            Message::user("先看 a.rs"),
            Message::assistant("结论：a.rs 里是旧实现，需要替换"),
            read_call("t1", "a.rs"),
            tool_result("t1", &"x".repeat(3_000), false),
            Message::user("继续"),
        ];
        // 热区只留最后一条 → 前面四条进入压缩
        let plan = plan(&messages, 1).expect("应产出摘要");

        assert_eq!(plan.replaced, 4);
        assert!(
            plan.digest.contains("[user] 先看 a.rs"),
            "用户正文带来源: {}",
            plan.digest
        );
        assert!(
            plan.digest
                .contains("[assistant] 结论：a.rs 里是旧实现，需要替换"),
            "助手正文带来源: {}",
            plan.digest
        );
        assert!(
            plan.digest.contains("history_search"),
            "要交代怎么取回: {}",
            plan.digest
        );
    }

    /// 工具输出被丢弃，但尾部报清「丢了几条、多少字节」——细节不在上下文，
    /// 模型该知道去检索，而不是以为没发生
    #[test]
    fn digest_drops_tool_output_but_reports_the_loss() {
        let messages = vec![
            read_call("t1", "a.rs"),
            tool_result("t1", &"x".repeat(3_000), false),
            Message::user("继续"),
        ];
        let plan = plan(&messages, 1).expect("应产出摘要");
        assert!(
            !plan.digest.contains("xxxx"),
            "工具输出正文不进摘要: {}",
            plan.digest
        );
        assert!(
            plan.digest.contains("1 条工具输出（3000 字节）"),
            "{}",
            plan.digest
        );
    }

    /// 错误输出同样丢弃，但条数单独报——「出过错」这件事不能被抹掉
    #[test]
    fn digest_counts_error_outputs() {
        let messages = vec![
            read_call("t1", "a.rs"),
            tool_result("t1", "error: boom", true),
            Message::user("继续"),
        ];
        let plan = plan(&messages, 1).expect("应产出摘要");
        assert!(!plan.digest.contains("boom"), "{}", plan.digest);
        assert!(plan.digest.contains("1 条是错误输出"), "{}", plan.digest);
    }

    /// 推理草稿只计数、不留正文
    #[test]
    fn digest_drops_reasoning_but_counts_it() {
        let thinking = Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::Thinking {
                text: "我应该先读一下".into(),
                signature: None,
            }],
        );
        let messages = vec![thinking, Message::user("继续")];
        let plan = plan(&messages, 1).expect("应产出摘要");
        assert!(!plan.digest.contains("我应该先读一下"), "{}", plan.digest);
        assert!(plan.digest.contains("1 段推理草稿"), "{}", plan.digest);
    }

    /// 边界落在结果上时向前让位：工具调用与结果整轮一起压
    #[test]
    fn plan_does_not_split_tool_pairs() {
        let messages = vec![
            read_call("t1", "a.rs"),
            tool_result("t1", &"x".repeat(1_000), false),
            Message::user("继续"),
        ];
        let replaced = plan(&messages, 1_500).map(|plan| plan.replaced);
        assert_ne!(replaced, Some(1), "边界不能落在结果上");
    }

    /// 整段历史都在热区里：没有可压的
    #[test]
    fn plan_returns_none_when_everything_is_hot() {
        let messages = vec![Message::user("只有一句")];
        assert!(plan(&messages, 100_000).is_none());
    }
}
