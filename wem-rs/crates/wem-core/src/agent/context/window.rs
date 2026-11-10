//! ContextWindow — 当前 Agent 的内存工作视图。
//!
//! 历史事实在 AgentEventLog；这里只保存恢复/追加/折叠后的有效消息。窗口
//! 是 ContextManager 的治理对象，不直接暴露可变 Vec，避免调用方绕过折叠
//! 和恢复规则。

use wem_protocol::message::Message;
use wem_protocol::session::MessageSource;

use super::compact::CompactOutcome;

#[derive(Default)]
pub(crate) struct ContextWindow {
    messages: Vec<Message>,
}

impl ContextWindow {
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
    /// `retained_tail` 是压缩产物；消息来源从原窗口对应位置找回。若快照
    /// 基线已经大于当前窗口，说明期间发生过别的折叠，本结果过期并直接拒绝。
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
        let tail_sources: Vec<MessageSource> = self
            .messages
            .get(tail_start..outcome.base_len)
            .unwrap_or_default()
            .iter()
            .map(|message| message.source)
            .collect();

        let mut next = Vec::with_capacity(outcome.retained_tail.len() + appended.len() + 1);
        let mut summary = outcome.summary.clone();
        summary.source = MessageSource::Compact;
        next.push(summary);
        for (message, source) in outcome.retained_tail.iter().zip(tail_sources) {
            let mut message = message.clone();
            message.source = source;
            next.push(message);
        }
        next.extend(appended);
        self.messages = next;
        true
    }
}
