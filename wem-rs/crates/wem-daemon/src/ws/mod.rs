//! WebSocket + JSON-RPC 端点（`/ws`）
//!
//! 客户端连上后发 JSON-RPC 2.0 请求，server 返回响应；`chat_room.send` 走流式
//! （server→client notification 推送 AgentEvent）。
//!
//! 模块组织：
//! - [`jsonrpc`] — JSON-RPC 2.0 协议类型（请求/响应/通知 + 错误码）
//! - [`handler`] — 连接生命周期 + method 总路由 + 应答辅助（`/ws` 入口在此）
//! - [`agent_rpc`] — `chat_room*` / `agent.*` 命名空间的 handler（会话/聊天/权限/模型/统计）
//! - [`knowledge_rpc`] — `documents.*` / `blocks.*` 命名空间的 handler（知识库 CRUD）
//! - [`broadcaster`] — store 变更 → 全部连接的 notification 广播

mod agent_rpc;
pub(crate) mod broadcaster;
mod handler;
pub(crate) mod jsonrpc;
mod knowledge_rpc;

// 外部入口（server.rs 路由注册）+ 子模块共享辅助（decode/to_value/push_chat/notify）
pub use broadcaster::spawn_store_broadcaster;
pub use handler::{WsSink, WsState, ws_handler};
pub(crate) use handler::{decode, push_chat, to_value};
