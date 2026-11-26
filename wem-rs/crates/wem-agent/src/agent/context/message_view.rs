//! MessageView — 当前 Agent 从历史派生出的有效消息列表。
//!
//! 历史事实在 AgentMessageLog；这里只保存恢复、追加和折叠后的有效消息。
//! 它不包含 system prompt 或工具声明，那些内容在 ModelContext 组装时加入。

use wem_protocol::agent::message::{Message, MessageKind};

#[derive(Default)]
pub(crate) struct MessageView {
    messages: Vec<Message>,
}

/// 一次折叠：一条消息顶替列表的一段前缀，其余原样保留。
///
/// 折叠的正文（摘要说什么、丢了什么）由压缩阶段生成，这里只认形状：顶替
/// 多少条、当时列表有多长。尾部不复制内容：应用时直接取原视图里 replaced
/// 起的消息。约定 replaced ≤ snapshot_len——replaced 是从那份快照里数出来的
/// 边界，不可能比快照本身更长。
pub(crate) struct MessageFold {
    /// 顶替被折叠段的消息：一次折叠的产物就是一条检查点消息
    pub(crate) summary: Message,
    /// 被顶替的条数：原列表前 replaced 条进入折叠，由 summary 取代
    pub(crate) replaced: usize,
    /// 生成结果时列表的长度，用来识别过期结果
    pub(crate) snapshot_len: usize,
}

impl MessageFold {
    /// 压缩产物：正文变成一条检查点消息，记下它取代到哪一条、基于多长的快照。
    ///
    /// 来源固定为 Compact，两个产出方（机械折叠、LLM 摘要）不必各写一遍：
    /// 下一次摘要靠这个 kind 认出上一版检查点，账本重放也按它划边界。
    pub(crate) fn new(summary: String, replaced: usize, snapshot_len: usize) -> Self {
        let mut summary = Message::user(summary);
        summary.kind = MessageKind::Compact;
        Self {
            summary,
            replaced,
            snapshot_len,
        }
    }

    /// 保留的尾部条数：边界从尾部看的那一面，由 replaced 与快照长度推出。
    /// 不另存一份——同一个边界存两份，迟早改一处漏一处
    pub(crate) fn keep_tail(&self) -> usize {
        self.snapshot_len.saturating_sub(self.replaced)
    }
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

    /// 这份折叠还适用于当前视图吗：结果基于的快照不能比当前长度长。
    /// 快照之后视图只会追加或整段折叠，短了就说明期间发生过别的折叠，
    /// replaced 这个下标已经指不到原处。过期判据唯一定义处——判在写账本
    /// 之前（见 ContextManager::apply_compact），过期就整笔丢弃
    pub(crate) fn accepts(&self, snapshot_len: usize) -> bool {
        snapshot_len <= self.messages.len()
    }

    /// 应用折叠：summary + 原视图里 replaced 起的全部消息（被保留的尾部 +
    /// 快照之后新增的条目）。
    ///
    /// 尾部直接取原消息（不复制、不改 kind）：它就是「没参与压缩的那部分上下文」。
    /// 调用方必须先过 accepts：过期结果的 replaced 指不到原处，切错区间就是
    /// 静默丢消息。这里不再返回「被拒」——账本一旦写了就收不回，判据只能留在
    /// 写之前那一步
    pub(crate) fn fold(&mut self, fold: MessageFold) {
        debug_assert!(
            self.accepts(fold.snapshot_len),
            "折叠必须先在 accepts 过筛：过期结果的 replaced 指不到原处"
        );
        let tail = &self.messages[fold.replaced..];
        let mut next = Vec::with_capacity(tail.len() + 1);
        next.push(fold.summary);
        next.extend(tail.iter().cloned());
        self.messages = next;
    }
}
