//! 消息种类 — 一条账本消息在上下文里的语义类别（内部这一份）
//!
//! 出线的另一份同名（wem-protocol 的 message），由 daemon 逐档投影过去：那边
//! 加一种种类，投影的 match 先编译不过。
//!
//! 放在账本里而不是别处：种类是账本消息的一个部件（发送者 / 种类 / 内容块），
//! 内核其余地方（上下文组装、压缩、索引）读的都是账本消息上的这个字段。

use serde::{Deserialize, Serialize};

use wem_provider::ContentBlock;

/// 一条内容消息的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    User,
    Assistant,
    ToolResult,
    Environment,
    Hook,
    Compact,
    SubAgent,
    Notice,
}

impl MessageKind {
    /// 是否属于用户可见的对话历史（控制记录和现场注入不算）。
    pub fn is_history_visible(self) -> bool {
        matches!(
            self,
            Self::User | Self::Assistant | Self::ToolResult | Self::SubAgent | Self::Notice
        )
    }

    /// 该种类能不能装这个内容块。构造纪律只有这一份：LedgerMessage::build 照它核，
    /// 文本类种类至少有正文这一条由各自的构造入口保证（参数就是正文）
    pub(crate) fn accepts(self, block: &ContentBlock) -> bool {
        match self {
            // 用户消息：正文 + 附件图片
            Self::User => matches!(
                block,
                ContentBlock::Text { .. } | ContentBlock::Image { .. }
            ),
            // 助手消息：思考链 + 正文 + 工具调用
            Self::Assistant => matches!(
                block,
                ContentBlock::Text { .. }
                    | ContentBlock::Thinking { .. }
                    | ContentBlock::ToolUse { .. }
            ),
            // 工具结果：一条消息装的就是结果块本身
            Self::ToolResult => matches!(block, ContentBlock::ToolResult { .. }),
            // 注入类与系统提示：只有正文（模型据此区分「谁在说」靠 sender）
            Self::Environment | Self::Hook | Self::Compact | Self::SubAgent | Self::Notice => {
                matches!(block, ContentBlock::Text { .. })
            }
        }
    }
}

impl std::fmt::Display for MessageKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::ToolResult => "tool_result",
            Self::Environment => "environment",
            Self::Hook => "hook",
            Self::Compact => "compact",
            Self::SubAgent => "sub_agent",
            Self::Notice => "notice",
        })
    }
}

impl MessageKind {
    /// 线上那一档。种类两边各一份，而客户端读的事件由内核直接构造
    /// （AgentEvent 就是线上形状），所以这一层映射落在内核出线的那一处；
    /// daemon 的投影里另有一份同构的映射，给消息本体用
    pub(crate) fn to_protocol(self) -> wem_protocol::MessageKind {
        match self {
            Self::User => wem_protocol::MessageKind::User,
            Self::Assistant => wem_protocol::MessageKind::Assistant,
            Self::ToolResult => wem_protocol::MessageKind::ToolResult,
            Self::Environment => wem_protocol::MessageKind::Environment,
            Self::Hook => wem_protocol::MessageKind::Hook,
            Self::Compact => wem_protocol::MessageKind::Compact,
            Self::SubAgent => wem_protocol::MessageKind::SubAgent,
            Self::Notice => wem_protocol::MessageKind::Notice,
        }
    }
}
