//! re-export 注入协议类型（定义在 wem-protocol）
//!
//! ContextFragment / SimpleFragment 是「消息注入协议」，客户端构造、服务端裁剪，
//! 双方共享同一约定。内核通过 `crate::agent::injection::{...}` 使用。

pub use wem_protocol::injection::{ContextFragment, SimpleFragment};
