//! 线上那半边：一条请求进来，一帧应答或通知出去。
//!
//! - connection — 握手与鉴权（Origin）、每条连接的读写循环、连接的共享状态
//! - inbound — 反方向：请求里的线上词汇换成内核词汇
//! - projection — 投影：内核对象换成线上对象（账本消息、历史页、上下文、名册、
//!   快照、统计、会话摘要、任务输出、文档与块树）
//! - reply — 一次性请求的形状：参数解成类型、结果序列化、按 id 回包
//! - stream — 每连接的发送队列（sink）、订阅与 epoch+seq 续传（subscription）、
//!   事件推送与变更广播（projection）

pub(crate) mod connection;
pub(crate) mod inbound;
pub(crate) mod projection;
pub(crate) mod reply;
pub(crate) mod stream;
