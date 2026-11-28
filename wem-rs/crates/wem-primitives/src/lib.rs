//! wem-primitives — 接口对象与内部对象共用的最小词汇
//!
//! 内容块、角色、发送者这几样，契约层（wem-protocol）、内核（wem-agent）、
//! 提供方接入（wem-provider）三边都要用。它们住在这里而不是任何一方，是因为
//! 谁都不拥有它们：形状由「三边都要一致」这件事决定，不由任何一方说了算。
//! 于是任何一方改形状，另两方的编译当场说话。
//!
//! 用量（一次请求的 input/output/缓存分量）不在这里：它是服务商产出的对象，
//! 形状由「供应商报什么字段」决定，属于 wem-provider；线上那份是契约自己的
//! 类型，由接入方投影，两套各归各家。
//!
//! 原子的判断标准只有一条：只有一条字段集合、没有任何一方的专属字段、被
//! 三个以上 crate 需要。复合对象（Message、事件、快照、端点形状）留在各自的
//! 层里，不进这里。

#![warn(unreachable_pub)]

pub mod content;
pub mod id;
pub mod role;

pub use content::{ContentBlock, ToolArtifactRef};
pub use id::MessageSender;
pub use role::Role;
