//! 账本写入的指令与落盘回调。谁往账本写什么，由这几个形状说了算；落在哪张表、
//! 怎么落，归会话与存储实现，指令本身谁都可以引用

use std::sync::Arc;

use wem_protocol::wire::agent::run::RunEnded;

use super::LedgerMessage;

/// 写入历史时使用的命令。LedgerMessage 和 HistoryAction 分别路由到各自存储。
#[derive(Debug, Clone)]
pub(crate) enum HistoryWrite {
    Message(LedgerMessage),
    Compact {
        /// 必须是 Compact 消息（LedgerMessage::compact 构造）：重放靠种类认出
        /// 压缩边界，写入侧不改它的种类
        summary: LedgerMessage,
        /// 被取代的前导消息条数（从当前消息列表头部算起）；0 = 只写了压缩消息。
        /// 账本据此换算成边界 seq，尾部内容不复制
        replaced_messages: usize,
    },
    Clear,
    Rewind {
        target_seq: i64,
        snapshot_point: Option<String>,
        reason: String,
        notice: LedgerMessage,
    },
    RunEnded {
        run: RunEnded,
    },
}

/// 待处理输入的非历史写入指令。历史侧的写入都走 HistoryWrite；只有尚未进入
/// 对话的输入需要单独的入队与销账。崩溃恢复不做「重新入队」：没消费的输入
/// 由 claim_pending_queued_inputs 原样转成正式消息并销账（转正与删账同一事务）
#[derive(Debug, Clone)]
pub(crate) enum InputCommand {
    Enqueue {
        id: String,
        delivery: wem_protocol::wire::agent::run::DeliveryMode,
        message: LedgerMessage,
    },
    Claim {
        ids: Vec<String>,
    },
}

/// 历史写入回调（装配时注入）。落盘键（主 = 会话 id、子 = agent_id）在构造
/// 闭包时固化，不随调用传递——AgentLoop 不知道自己写哪条流，也不该知道。
pub(crate) type PersistFn = Arc<dyn Fn(HistoryWrite) -> Result<(), String> + Send + Sync>;

/// 输入账本写入回调（装配时注入）
pub(crate) type InputPersistFn = Arc<dyn Fn(InputCommand) -> Result<(), String> + Send + Sync>;
