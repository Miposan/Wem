//! 账本 — 内核这一侧的「一条消息」，它用的词汇，以及往账本里写什么
//!
//! - message — LedgerMessage：账本里的一条消息（发送者 + 种类 + 内容块）
//! - sender / kind — 那条消息的两个部件的内部定义（出线各有同名的一份）
//! - history — 历史操作：账本上消息之外的第二类事实（压缩 / 清空 / 回退 / Run 收尾）
//! - write — 写入指令与落盘回调：谁往账本写什么，由这几个形状说了算

mod history;
mod kind;
mod message;
mod sender;
mod write;

pub use history::{HistoryAction, RunEnded, RunOutcome};
pub use kind::MessageKind;
pub use message::LedgerMessage;
pub use sender::MessageSender;
pub(crate) use write::{HistoryWrite, InputCommand, InputPersistFn, PersistFn};
