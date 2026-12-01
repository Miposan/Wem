//! 线上那半边：一条请求进来，一帧应答或通知出去。
//!
//! - connection — 握手与鉴权（Origin）、每条连接的读写循环、连接的共享状态
//! - projection — 内核词汇与线上词汇互译：出线（账本消息、历史页、上下文、名册、
//!   快照、统计、会话摘要、任务输出、文档与块树）、入线、事件通知
//! - reply — 一次性请求的形状：参数解成类型、结果序列化、按 id 回包
//! - stream — 每连接的发送队列（sink）、订阅与 epoch+seq 续传（subscription）

pub(crate) mod connection;
pub(crate) mod projection;
pub(crate) mod reply;
pub(crate) mod stream;
