//! 订阅与续传：一条连接持有的订阅、断线补齐的水位、每会话一条的转发任务。
//! 转发任务只往这条连接的发送队列投递；落后只在能显式让客户端重新同步的两条路上丢帧。

mod forward;
mod methods;
mod watermark;

pub(crate) use forward::push_chat;
pub(crate) use methods::{
    ConnectionSubscriptions, agent_subscribe, agent_unsubscribe, session_subscribe,
    session_unsubscribe,
};
