//! MessageView — 当前 Agent 从历史派生出的有效消息列表。
//!
//! 历史事实在 AgentMessageLog；这里只保存恢复、追加和折叠后的有效消息。
//! 它不包含 system prompt 或工具声明，那些内容在 ModelContext 组装时加入。

use wem_protocol::message::{Message, MessageKind};

use super::compact::CompactOutcome;

#[derive(Default)]
pub(crate) struct MessageView {
    messages: Vec<Message>,
}

impl MessageView {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set(&mut self, messages: Vec<Message>) {
        self.messages = messages;
    }

    pub(crate) fn as_slice(&self) -> &[Message] {
        &self.messages
    }

    pub(crate) fn to_vec(&self) -> Vec<Message> {
        self.messages.clone()
    }

    pub(crate) fn append(&mut self, message: Message) {
        self.messages.push(message);
    }

    pub(crate) fn clear(&mut self) {
        self.messages.clear();
    }

    /// 应用压缩折叠：摘要 + 保留尾部 + 快照之后新增的条目。
    ///
    /// `retained_tail` 是压缩产物；消息来源从原消息视图对应位置找回。
    /// 若快照基线已经大于当前长度，说明期间发生过别的折叠，本结果过期并拒绝。
    pub(crate) fn apply_compact(&mut self, outcome: &CompactOutcome) -> bool {
        if outcome.base_len > self.messages.len() {
            return false;
        }

        let appended = self
            .messages
            .get(outcome.base_len..)
            .unwrap_or_default()
            .to_vec();
        let tail_start = outcome.base_len.saturating_sub(outcome.retained_tail.len());
        let tail_kinds: Vec<MessageKind> = self
            .messages
            .get(tail_start..outcome.base_len)
            .unwrap_or_default()
            .iter()
            .map(|message| message.kind)
            .collect();

        let mut next = Vec::with_capacity(outcome.retained_tail.len() + appended.len() + 1);
        let mut summary = outcome.summary.clone();
        summary.kind = MessageKind::Compact;
        next.push(summary);
        for (message, kind) in outcome.retained_tail.iter().zip(tail_kinds) {
            let mut message = message.clone();
            message.kind = kind;
            next.push(message);
        }
        next.extend(appended);
        self.messages = next;
        true
    }
}
