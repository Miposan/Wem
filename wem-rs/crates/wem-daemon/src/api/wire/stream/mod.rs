//! 一条连接上的流，按生命周期分两份：发送队列（每连接一份）、订阅与续传
//! （每会话一份）。事件投影不在这里，在 wire::projection::events。

pub(crate) mod sink;
mod subscription;

pub(crate) use sink::{WsSink, start_writer};
pub(crate) use subscription::{
    ConnectionSubscriptions, agent_subscribe, agent_unsubscribe, push_chat, session_subscribe,
    session_unsubscribe,
};
