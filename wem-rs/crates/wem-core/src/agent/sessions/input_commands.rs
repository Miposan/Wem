//! 待处理输入的非历史写入指令。
//!
//! 对话、压缩、清空、回退和运行结束都直接以 `Message` 追加到历史列表；
//! 只有尚未进入对话的输入需要单独的入队/销账指令。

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
