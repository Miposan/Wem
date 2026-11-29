//! LedgerMessage — 账本里的一条消息：发送者 + 语义类别 + 内容块
//!
//! 内核自己用的那一份。出线的另一份在 wem-protocol（Message，多一个时间戳），
//! 由 daemon 在出线处逐块、逐档投影。时刻不在这里：它属于持久层
//! （agent_messages 的 created_at_ms 列），同一条消息在内存里没有「什么时候
//! 写的」这个问题。
//!
//! ## 构造纪律
//!
//! 种类决定内容块的合法形状（规则只有一份，在本模块的 MessageKind::accepts）。
//! 这条约束由唯一构造入口（下面 impl 的各构造函数）守着，字段不开放；改写
//! 历史（截断正文、丢过程块、修工具配对）走 content_mut，它不改种类。

use serde::{Deserialize, Serialize};
use wem_provider::ContentBlock;

use super::{MessageKind, MessageSender};

// 字段私有：种类与内容块能不能搭配，由构造函数说了算；反序列化不设防——
// 历史数据按当时写下的样子还原
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerMessage {
    /// 谁发出了这条消息。该字段开放，供来源、工具和插件扩展。
    sender: MessageSender,
    /// 消息在上下文中的语义类别。该字段封闭，驱动 Provider 投影和历史重放。
    kind: MessageKind,
    content: Vec<ContentBlock>,
}

impl LedgerMessage {
    // ─── 构造 ─────────────────────────────────────────────
    //
    // 每个种类一个入口，种类与内容形状在入口处配好。发送者在构造时定下：
    // 单一声部的种类（用户 / 助手 / 工具 / 环境 / hook）不暴露它，带来源的
    // 种类（notice / sub_agent / compact）与块式入口按参数收。

    /// 用户输入的正文
    pub fn user(text: impl Into<String>) -> Self {
        Self::build(
            MessageSender::new(MessageSender::USER),
            MessageKind::User,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 用户消息的块式形态（正文 + 附件图片）。发送者是来源：排队输入回到
    /// 历史时挂 agent:<id>，客户端与内核按它区分谁说的
    pub fn user_blocks(sender: impl Into<MessageSender>, blocks: Vec<ContentBlock>) -> Self {
        Self::build(sender, MessageKind::User, blocks)
    }

    /// 助手回复的正文
    pub fn assistant(text: impl Into<String>) -> Self {
        Self::build(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 助手消息的块式形态（思考 + 正文 + 工具调用）
    pub fn assistant_blocks(sender: impl Into<MessageSender>, blocks: Vec<ContentBlock>) -> Self {
        Self::build(sender, MessageKind::Assistant, blocks)
    }

    /// 纯文字工具结果（常见路径的便捷构造，内部包成 Text 子块）
    pub fn tool_result(
        tool_use_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::tool_results(
            MessageSender::new(MessageSender::TOOL),
            vec![ContentBlock::ToolResult {
                tool_use_id: tool_use_id.into(),
                content: vec![ContentBlock::Text {
                    text: content.into(),
                }],
                is_error,
                artifact: None,
            }],
        )
    }

    /// 一条工具结果消息装多个结果块：一步的全部结果合并在一条里（并行批次
    /// 必须同序）、带图片、带 artifact 的都走这里，块由调用方拼
    pub fn tool_results(sender: impl Into<MessageSender>, blocks: Vec<ContentBlock>) -> Self {
        Self::build(sender, MessageKind::ToolResult, blocks)
    }

    /// 环境注入（工作目录、时间这类现场变化）
    pub fn environment(text: impl Into<String>) -> Self {
        Self::build(
            MessageSender::new(MessageSender::ENVIRONMENT),
            MessageKind::Environment,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// hook 注入（生命周期钩子的附加说明）
    pub fn hook(text: impl Into<String>) -> Self {
        Self::build(
            MessageSender::new(MessageSender::HOOK),
            MessageKind::Hook,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 压缩摘要（折叠历史的替身）。发送者随来源：内存里的检查点挂 user
    /// （与折叠前的形态一致），账本重放与测试里也有 system 形态
    pub fn compact(sender: impl Into<MessageSender>, text: impl Into<String>) -> Self {
        Self::build(
            sender,
            MessageKind::Compact,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 子 agent 交回启动者的汇报（发送者是那个子 agent 的 id）
    pub fn sub_agent(sender: impl Into<MessageSender>, text: impl Into<String>) -> Self {
        Self::build(
            sender,
            MessageKind::SubAgent,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 系统提示、任务通知、机器催促（发送者即来源标记：system / timer /
    /// task:<id> / runtime-nudge…）
    pub fn notice(sender: impl Into<MessageSender>, text: impl Into<String>) -> Self {
        Self::build(
            sender,
            MessageKind::Notice,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 唯一内核：三个字段在这里凑齐，顺手核对种类与内容块的搭配。
    /// 不合法是调用方的 bug，debug 构建（含全部测试）当场停下，线上不为它
    /// 付运行期分支。工具结果不许空：空的结果块列表在线上就是个孤儿结果
    fn build(
        sender: impl Into<MessageSender>,
        kind: MessageKind,
        content: Vec<ContentBlock>,
    ) -> Self {
        debug_assert!(
            content.iter().all(|block| kind.accepts(block))
                && (kind != MessageKind::ToolResult || !content.is_empty()),
            "{kind} 不接受这些内容块: {content:?}"
        );
        Self {
            sender: sender.into(),
            kind,
            content,
        }
    }

    // ─── 读 ───────────────────────────────────────────────

    pub fn sender(&self) -> &MessageSender {
        &self.sender
    }

    pub fn kind(&self) -> MessageKind {
        self.kind
    }

    pub fn content(&self) -> &[ContentBlock] {
        &self.content
    }

    /// 改写块内容：丢弃过程块、截断正文、修工具调用与结果的配对都在这上面
    /// 做（历史重写不改种类，也不该把块换成该种类不接受的类型）
    pub fn content_mut(&mut self) -> &mut Vec<ContentBlock> {
        &mut self.content
    }

    pub fn text_content(&self) -> Option<&str> {
        self.content.iter().find_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
    }

    /// 三个部件一次取齐（出线投影用）。刻意写成穷尽解构而不是逐个调访问器：
    /// 账本消息将来加字段时，这一行先编译不过，投影不会静默漏掉一段事实
    pub fn parts(&self) -> (&MessageSender, MessageKind, &[ContentBlock]) {
        let Self {
            sender,
            kind,
            content,
        } = self;
        (sender, *kind, content)
    }
}

#[cfg(test)]
mod tests {
    use super::LedgerMessage;
    use crate::agent::ledger::{MessageKind, MessageSender};
    use wem_provider::ContentBlock;

    /// 序列化形状是账本里那一列的约定：三个字段平铺。没有时间戳——时刻在
    /// agent_messages 的列上，不在消息自己身上
    #[test]
    fn ledger_message_serializes_as_three_fields() {
        let encoded = serde_json::to_value(LedgerMessage::user("hi")).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "sender": "user",
                "kind": "user",
                "content": [{ "type": "text", "text": "hi" }],
            })
        );
    }

    /// 种类与内容块的搭配在构造入口就把关：错配在 debug 构建里当场停下
    #[test]
    #[should_panic(expected = "不接受这些内容块")]
    fn tool_result_rejects_a_bare_text_block() {
        let _ = LedgerMessage::tool_results(
            MessageSender::new(MessageSender::TOOL),
            vec![ContentBlock::Text { text: "x".into() }],
        );
    }

    /// 老账本行带着 created_at_ms 字段（接口形状直接落过盘）：反序列化忽略
    /// 不认识的键，历史读得回来
    #[test]
    fn old_payload_with_a_timestamp_still_decodes() {
        let payload = serde_json::json!({
            "sender": "user",
            "kind": "user",
            "content": [{ "type": "text", "text": "old row" }],
            "created_at_ms": 42,
        });
        let message: LedgerMessage = serde_json::from_value(payload).unwrap();
        assert_eq!(message.kind(), MessageKind::User);
        assert_eq!(message.text_content(), Some("old row"));
    }
}
