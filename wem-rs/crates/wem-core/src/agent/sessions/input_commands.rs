//! 待处理输入的非历史写入指令。
//!
//! 历史侧的写入（追加消息、压缩边界、清空、回退、运行结束）都走 HistoryWrite；
//! 只有尚未进入对话的输入需要单独的入队（Enqueue）与销账（Claim）指令——
//! 它们属于输入账本，崩溃恢复靠重放这本账把没消费的输入重新入队。

use wem_protocol::message::Message;

pub const MAIN_ACTOR: &str = "main";
pub const USER_ACTOR: &str = "user";

#[derive(Debug, Clone)]
pub enum InputCommand {
    Enqueue {
        id: String,
        delivery: wem_protocol::session::DeliveryMode,
        message: Message,
    },
    Claim {
        ids: Vec<String>,
    },
}
