//! WS 连接处理 —— /ws 入口、消息循环、method 总路由与应答辅助
//!
//! 【数据流】客户端连上 → connection 的 ws_handler upgrade → handle_socket 消息循环
//! （split 出 sink 共享给推送 task）→ 每条文本按 JSON-RPC 解析 → dispatch
//! 按 method 前缀路由到 agent_rpc / knowledge_rpc → 应答/错误映射。
//!
//! 并发收发：axum 0.8 的 WebSocket 是 Stream + Sink，用 split 拆成
//! sink（推送）+ stream（收请求），sink 用 Arc<Mutex> 共享给 agent.chat 推送 task。
//!
//! - connection — 连接的生命周期：/ws 入口、Origin 闸门、消息循环
//! - subscribe — session/agent 的订阅与取消、断线重连的补发
//! - forwarding — 订阅建立后的转发任务、session.send 的启动端
//! - dispatch — method → 命名空间 → 各组处理函数
//! - respond — 解参数、翻译错误、发响应与通知
//! - api_key — 配置密钥的打码与还原

mod api_key;
mod connection;
mod dispatch;
mod forwarding;
mod respond;
mod subscribe;

pub(crate) use api_key::{mask_api_key, restore_api_keys};
pub(crate) use connection::{WsSink, WsState, ws_handler};
pub(crate) use forwarding::push_chat;
pub(crate) use respond::{decode, decode_base64, map_snapshot_error, notify, to_value};
