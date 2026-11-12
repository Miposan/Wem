//! MessageIndex — 从 Message 列表派生的分类索引。
//!
//! 索引不保存消息正文，也不承担持久事实；消息列表变化后重新计算即可。

use std::collections::BTreeMap;

use wem_protocol::message::{Message, MessageKind};

#[derive(Debug, Clone, Default)]
pub struct MessageIndex {
    pub message_count: usize,
    pub context_message_count: usize,
    pub by_kind: BTreeMap<MessageKind, usize>,
    pub by_sender: BTreeMap<String, usize>,
}

impl MessageIndex {
    pub fn from_messages(messages: &[Message]) -> Self {
        let mut index = Self::default();
        for message in messages {
            index.message_count += 1;
            if message.is_context_visible() {
                index.context_message_count += 1;
            }
            *index.by_kind.entry(message.kind).or_default() += 1;
            *index
                .by_sender
                .entry(message.sender.as_str().to_string())
                .or_default() += 1;
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::MessageIndex;
    use wem_protocol::message::{Message, MessageKind, MessageSender};

    #[test]
    fn classifies_custom_senders_and_kinds() {
        let messages = [
            Message::from_parts(MessageSender::app("shell"), MessageKind::Notice, Vec::new()),
            Message::from_parts(
                MessageSender::app("shell"),
                MessageKind::ToolResult,
                Vec::new(),
            ),
        ];
        let index = MessageIndex::from_messages(&messages);

        assert_eq!(index.message_count, 2);
        assert_eq!(index.context_message_count, 2);
        assert_eq!(index.by_kind[&MessageKind::Notice], 1);
        assert_eq!(index.by_kind[&MessageKind::ToolResult], 1);
        assert_eq!(index.by_sender["app:shell"], 2);
    }
}
