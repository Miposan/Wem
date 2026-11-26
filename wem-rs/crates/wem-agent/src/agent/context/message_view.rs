//! MessageView — 当前 Agent 从历史派生出的有效消息列表。
//!
//! 历史事实在 AgentMessageLog；这里只保存恢复、追加和折叠后的有效消息。
//! 它不包含 system prompt 或工具声明，那些内容在 ModelContext 组装时加入。

use wem_protocol::agent::message::Message;

#[derive(Default)]
pub(crate) struct MessageView {
    messages: Vec<Message>,
}

/// 一次折叠：一条消息顶替列表的一段前缀，其余原样保留。
///
/// 折叠的产物（摘要正文与它该带的来源）由压缩阶段生成，这里只认形状：顶替
/// 多少条、当时列表有多长。
pub(crate) struct MessageFold {
    /// 顶替被折叠段的消息
    pub(crate) summary: Message,
    /// 被顶替的条数：原列表前 replaced 条进入折叠，由 summary 取代
    pub(crate) replaced: usize,
    /// 生成结果时列表的长度，用来识别过期结果
    pub(crate) snapshot_len: usize,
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

    /// 应用折叠：summary + 原视图里 replaced 起的全部消息（被保留的尾部 +
    /// 快照之后新增的条目）。
    ///
    /// 尾部直接取原消息（不复制、不改 kind）：它就是「没参与压缩的那部分上下文」。
    /// 若快照基线已经大于当前长度，说明期间发生过别的折叠，本结果过期并拒绝。
    pub(crate) fn fold(&mut self, fold: MessageFold) -> bool {
        if fold.snapshot_len > self.messages.len() {
            return false;
        }

        // replaced 由快照推出（snapshot_len − 保留条数），上面那道守卫保证它不超长
        let mut next = Vec::with_capacity(self.messages.len() - fold.replaced + 1);
        next.push(fold.summary);
        next.extend(self.messages[fold.replaced..].iter().cloned());
        self.messages = next;
        true
    }
}
