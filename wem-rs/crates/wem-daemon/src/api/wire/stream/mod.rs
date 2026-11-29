//! 一条连接上的流，按生命周期分三份：发送队列（每连接一份）、订阅与续传
//! （每会话一份）、事件投影（纯转换）。

mod projection;
mod sink;
mod subscription;

pub(crate) use projection::spawn_knowledge_broadcaster;
pub(crate) use sink::{WsSink, start_writer};
pub(crate) use subscription::{
    ConnectionSubscriptions, agent_subscribe, agent_unsubscribe, push_chat, session_subscribe,
    session_unsubscribe,
};
