//! MessageView — 当前 Agent 从历史派生出的有效消息列表。
//!
//! 历史事实在 AgentMessageLog；这里只保存恢复、追加和折叠后的有效消息。
//! 它不包含 system prompt 或工具声明，那些内容在 ModelContext 组装时加入。

use wem_protocol::agent::message::{Message, MessageKind};

use super::compaction::compact::CompactOutcome;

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

    /// 应用压缩：压缩消息 + 原视图里最后 `keep_tail` 条 + 快照之后新增的条目。
    ///
    /// 尾部直接取原消息（不复制、不改 kind）：它就是「没参与压缩的那部分上下文」。
    /// 若快照基线已经大于当前长度，说明期间发生过别的折叠，本结果过期并拒绝。
    pub(crate) fn apply_compact(&mut self, outcome: &CompactOutcome) -> bool {
        if outcome.base_len > self.messages.len() {
            return false;
        }
        let tail_start = outcome.base_len.saturating_sub(outcome.keep_tail);

        let mut next = Vec::with_capacity(self.messages.len() - tail_start + 1);
        let mut summary = outcome.summary.clone();
        summary.kind = MessageKind::Compact;
        next.push(summary);
        next.extend(self.messages[tail_start..].iter().cloned());
        self.messages = next;
        true
    }
}
