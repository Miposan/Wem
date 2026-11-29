//! MessageIndex — 从 LedgerMessage 列表派生的分类索引。
//!
//! 索引不保存消息正文，也不承担持久事实；消息列表变化后重新计算即可。

use std::collections::BTreeMap;

use crate::agent::ledger::MessageKind;

use crate::agent::ledger::LedgerMessage;

#[derive(Debug, Clone, Default)]
pub struct MessageIndex {
    pub message_count: usize,
    pub by_kind: BTreeMap<MessageKind, usize>,
    pub by_sender: BTreeMap<String, usize>,
}

impl MessageIndex {
    pub fn from_messages(messages: &[LedgerMessage]) -> Self {
        let mut index = Self::default();
        for message in messages {
            index.message_count += 1;
            *index.by_kind.entry(message.kind()).or_default() += 1;
            *index
                .by_sender
                .entry(message.sender().as_str().to_string())
                .or_default() += 1;
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::MessageIndex;
    use crate::agent::ledger::MessageKind;
    use crate::agent::ledger::MessageSender;

    use crate::agent::ledger::LedgerMessage;

    #[test]
    fn classifies_custom_senders_and_kinds() {
        let messages = [
            LedgerMessage::notice(MessageSender::source("shell"), ""),
            LedgerMessage::sub_agent(MessageSender::source("shell"), ""),
        ];
        let index = MessageIndex::from_messages(&messages);

        assert_eq!(index.message_count, 2);
        assert_eq!(index.by_kind[&MessageKind::Notice], 1);
        assert_eq!(index.by_kind[&MessageKind::SubAgent], 1);
        assert_eq!(index.by_sender["source:shell"], 2);
    }
}
