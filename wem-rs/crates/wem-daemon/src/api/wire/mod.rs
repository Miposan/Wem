//! 线上那半边：一条请求进来，一帧应答或通知出去。
//!
//! - connection — 握手与鉴权（Origin）、每条连接的读写循环、连接的共享状态
//! - reply — 一次性请求的形状：参数解成类型、结果序列化、按 id 回包
//! - stream — 订阅、事件转发与 epoch+seq 续传、每连接的发送队列、变更广播

pub(crate) mod connection;
pub(crate) mod reply;
pub(crate) mod stream;
