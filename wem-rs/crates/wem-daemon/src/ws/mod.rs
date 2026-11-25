//! WebSocket + JSON-RPC 端点（/ws）
//!
//! 客户端连上后发 JSON-RPC 2.0 请求，server 返回响应；session.send 走流式
//! （server→client notification 推送 AgentEvent）。
//!
//! 模块组织：
//! - jsonrpc — 在 wem-protocol（两端共享；本模块只做 socket 管理）
//! - handler — 连接生命周期 + method 总路由 + 应答辅助（/ws 入口在此）
//! - agent_rpc — session* / agent.* 命名空间的 handler（会话/聊天/权限/模型/统计）
//! - audio_rpc — audio.* 命名空间的 handler（转写 / 音频配置读写 / 状态）
//! - knowledge_rpc — documents.* / blocks.* / assets.* 的处理（打开文档、改文档、放资源）
//! - broadcaster — 知识库变更 → 全部连接的 notification 广播

mod agent_rpc;
mod audio_rpc;
pub(crate) mod broadcaster;
mod handler;
pub(crate) mod knowledge_rpc;

// 外部入口（server.rs 路由注册）+ 子模块共享辅助（decode/to_value/push_chat/notify）
// jsonrpc 类型与错误码在 wem_protocol::jsonrpc（两端共享，handler 经此引用）
pub(crate) use broadcaster::spawn_knowledge_broadcaster;
pub(crate) use handler::{WsSink, WsState, ws_handler};
pub(crate) use handler::{decode, push_chat, to_value};
