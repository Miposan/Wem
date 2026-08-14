//! JSON-RPC 2.0 协议类型
//!
//! 参考 https://www.jsonrpc.org/specification 与 codex `app-server-protocol` 的设计理念：
//! 一个请求带 id 要响应；通知（notification）无 id 用于 server→client 的流式推送。
//! 这是 Wem 多端统一接入协议（替代裸 HTTP REST），跑在 WebSocket 之上。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// JSON-RPC 请求 id（数字或字符串）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(untagged)]
pub enum Id {
    Num(i64),
    Str(String),
}

/// 请求（带 id，必须响应）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    pub id: Id,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// 通知（无 id，不响应）——server 主动推送流式事件用
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl Notification {
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            method: method.into(),
            params,
        }
    }
}

/// 响应（result 与 error 互斥）
#[derive(Debug, Clone, Serialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: Id,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// RPC 错误对象
#[derive(Debug, Clone, Serialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

// ─── 标准错误码（JSON-RPC 2.0 spec §5.1）──────────────────────────
pub const PARSE_ERROR: i32 = -32700;
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;

// ─── 实现自定义错误码（-32000..=-32099，spec §5.1 保留范围）────────
pub const NOT_FOUND: i32 = -32001;
pub const VERSION_CONFLICT: i32 = -32002;
pub const CYCLE_REFERENCE: i32 = -32003;

impl Response {
    pub fn success(id: Id, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(id: Id, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}
