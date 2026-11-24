//! 待处理输入的非历史写入指令。
//!
//! 历史侧的写入（追加消息、压缩边界、清空、回退、运行结束）都走 HistoryWrite；
//! 只有尚未进入对话的输入需要单独的入队（Enqueue）与销账（Claim）指令——
//! 它们属于输入账本。崩溃恢复不做「重新入队」：没消费的输入由
//! claim_pending_queued_inputs 原样转成正式消息并销账（转正与删账同一事务，
//! 并发装载或中途崩溃都不会重投两次）。

use wem_protocol::agent::message::Message;

pub const MAIN_ACTOR: &str = "main";

#[derive(Debug, Clone)]
pub enum InputCommand {
    Enqueue {
        id: String,
        delivery: wem_protocol::agent::run::DeliveryMode,
        message: Message,
    },
    Claim {
        ids: Vec<String>,
    },
}
