//! JSON-RPC 2.0 编解码 — daemon 与客户端共用的单一实现
//!
//! 消息形状（Request / Response / Notification）与错误码在这一个文件定义，
//! 两端只做各自的 socket 管理，不再各自拼 JSON（对齐 Pi 的 protocol 包职责）。
//! serde 的 Tag 形态：serde(tag = "method") 手动实现（tag 内容因类型而异）。

use serde::{Deserialize, Serialize};

/// 协议语义版本（不兼容的协议变更时 +1；git 哈希标识构建，这个标识语义）。
/// server.info 返回、客户端连接时对比——语义版本不一致说明两端协议对不上。
pub const PROTOCOL_VERSION: u32 = 1;

// ─── 错误码（JSON-RPC 2.0 标准码 + 业务扩展段 -32xxx）──────────

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
/// wem 扩展段：请求体引用的资源不存在（会话 id / 文档 id 等）
pub const NOT_FOUND: i64 = -32001;
/// wem 扩展段：配置语义冲突（版本不匹配 / 校验失败）
pub const VERSION_CONFLICT: i64 = -32002;
/// wem 扩展段：知识块循环引用
pub const CYCLE_REFERENCE: i64 = -32003;

// ─── 消息形状 ─────────────────────────────────────────────────

/// 请求 id（数字或字符串，JSON-RPC 允许两种）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    Num(i64),
    Str(String),
}

/// 客户端 → 服务端的调用
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Request {
    pub jsonrpc: String,
    pub id: Id,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

impl Request {
    pub fn new(id: Id, method: &str, params: serde_json::Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            method: method.into(),
            params,
        }
    }
}

/// 服务端 → 客户端的调用结果
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Response {
    pub jsonrpc: String,
    pub id: Id,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn success(id: Id, result: serde_json::Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(id: Id, code: i64, message: String) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(RpcError { code, message }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

/// 服务端 → 客户端的事件推送（无 id，不期待应答）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Notification {
    pub jsonrpc: String,
    pub method: String,
    pub params: serde_json::Value,
}

impl Notification {
    pub fn new(method: &str, params: serde_json::Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            method: method.into(),
            params,
        }
    }
}

/// 参数直接内联的通知：`params` 是实现了 Serialize 的具体类型，省掉
/// 「先 to_value 建整棵 Value 树、再 to_string 遍历它」的中间结构。
/// 流式事件按条推送（每秒几十上百条 × 每连接），值得少一次分配与遍历
#[derive(serde::Serialize)]
pub struct NotificationRef<'a, T: serde::Serialize> {
    pub jsonrpc: &'static str,
    pub method: &'a str,
    pub params: &'a T,
}

impl<'a, T: serde::Serialize> NotificationRef<'a, T> {
    pub fn new(method: &'a str, params: &'a T) -> Self {
        Self {
            jsonrpc: "2.0",
            method,
            params,
        }
    }
}

// ─── 传输帧（单条 JSON 文本；流式按行分帧由 socket 层负责）────

/// 解析一帧文本：请求（有 id 有 method）、响应（有 id 无 method）、
/// 通知（无 id 有 method）。不符合任一形状返回 None（调用方回 PARSE_ERROR）。
pub fn parse_frame(text: &str) -> Option<Frame> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    v.get("jsonrpc").and_then(|j| j.as_str())?;
    let method = v.get("method").and_then(|m| m.as_str()).map(str::to_string);
    let id = v
        .get("id")
        .cloned()
        .and_then(|i| serde_json::from_value::<Id>(i).ok());
    match (id, method) {
        (Some(id), Some(method)) => {
            let params = v.get("params").cloned().unwrap_or(serde_json::Value::Null);
            Some(Frame::Request(Request {
                jsonrpc: "2.0".into(),
                id,
                method,
                params,
            }))
        }
        (None, Some(method)) => {
            let params = v.get("params").cloned().unwrap_or(serde_json::Value::Null);
            Some(Frame::Notification(Notification {
                jsonrpc: "2.0".into(),
                method,
                params,
            }))
        }
        (Some(id), None) => {
            let result = v.get("result").cloned();
            let error = v
                .get("error")
                .cloned()
                .and_then(|e| serde_json::from_value::<RpcError>(e).ok());
            Some(Frame::Response(Response {
                jsonrpc: "2.0".into(),
                id,
                result,
                error,
            }))
        }
        (None, None) => None,
    }
}

/// 传输帧的三种形态
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Request(Request),
    Response(Response),
    Notification(Notification),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frame_roundtrip_all_shapes() {
        let req =
            parse_frame(r#"{"jsonrpc":"2.0","id":1,"method":"agent.model.list","params":null}"#)
                .unwrap();
        assert!(matches!(req, Frame::Request(ref r) if r.method == "agent.model.list"));

        let resp = parse_frame(r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#).unwrap();
        assert!(matches!(resp, Frame::Response(ref r) if r.result == Some(json!({"ok": true}))));

        let err =
            parse_frame(r#"{"jsonrpc":"2.0","id":"a","error":{"code":-32001,"message":"nope"}}"#)
                .unwrap();
        assert!(
            matches!(err, Frame::Response(ref r) if r.error.as_ref().unwrap().code == NOT_FOUND)
        );

        let n = parse_frame(r#"{"jsonrpc":"2.0","method":"agent.event","params":{}}"#).unwrap();
        assert!(matches!(n, Frame::Notification(ref n) if n.method == "agent.event"));
    }

    #[test]
    fn frame_rejects_malformed() {
        assert!(parse_frame("not json").is_none());
        assert!(parse_frame(r#"{"id":1}"#).is_none()); // 缺 jsonrpc
        assert!(parse_frame(r#"{"jsonrpc":"2.0"}"#).is_none()); // 缺 id 和 method
    }

    #[test]
    fn notification_omits_none_fields() {
        let text = serde_json::to_string(&Notification::new("agent.event", json!({}))).unwrap();
        assert!(!text.contains("id"), "通知不应有序列号: {text}");
    }
}
