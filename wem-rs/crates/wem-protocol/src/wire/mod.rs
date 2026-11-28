//! 报文形状 —— 客户端与服务端之间传的东西。
//!
//! 判据：每个类型都得能回答「daemon 的哪个 RPC 方法或通知带它出线」。答不上来的
//! 不属于这一面（配置文件形状在 settings），tests/wire_reachability.rs 盯着这条。
//!
//! - agent / knowledge — 两个域，域里的类型按概念分文件
//! - jsonrpc — 信封与错误码；rpc — 方法名与通知名；commands — 内置命令表；
//!   folder_info — 文件夹信息；ack — 一次性回执；server_info — 版本标识。
//!   它们不属于某一个域，放在这一层

pub mod ack;
pub mod agent;
pub mod commands;
pub mod folder_info;
pub mod jsonrpc;
pub mod knowledge;
pub mod rpc;
pub mod server_info;
