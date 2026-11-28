//! 一次性请求的形状：参数解成类型、结果序列化成 Value、应答按请求 id 编号。

use axum::extract::ws::Message;
use serde_json::Value;

use wem_protocol::wire::jsonrpc::{Id, Response};

use super::stream::WsSink;
use crate::api::error::{self, AppError};

pub(crate) fn decode<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, AppError> {
    // 零拷贝：&Value 本身实现 Deserializer，不复制整棵参数树
    //（audio.transcribe 的 audio_b64 上限 10 MB，clone 会多一份完整副本）
    T::deserialize(params).map_err(|e| AppError::BadRequest(format!("参数错误: {e}")))
}

/// URL-safe 与标准两种字母表都接受（客户端实现自由）。音频和资源都用它解。
pub(crate) fn decode_base64(text: &str) -> Result<Vec<u8>, base64::DecodeError> {
    use base64::Engine;
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(text) {
        return Ok(bytes);
    }
    base64::engine::general_purpose::URL_SAFE.decode(text)
}

pub(crate) fn to_value<T: serde::Serialize>(v: T) -> Result<Value, AppError> {
    serde_json::to_value(v).map_err(|e| AppError::Internal(format!("序列化失败: {e}")))
}

/// 一条成功回包：结果按协议类型序列化。订阅方法自己拼回包（它们要动这条连接
/// 的转发任务，不经过处理函数那条路），形状仍是协议类型——序列化失败也回一帧
/// 可读的错误，不静默给客户端一个 null
pub(crate) fn success(id: Id, result: impl serde::Serialize) -> Response {
    match to_value(result) {
        Ok(value) => Response::success(id, value),
        Err(error) => error::to_response(id, error),
    }
}

/// 一个一次性请求的应答：成功带结果，失败换成错误码（唯一翻译在 api::error）。
pub(crate) fn answer(id: Id, result: Result<Value, AppError>) -> Response {
    match result {
        Ok(value) => Response::success(id, value),
        Err(error) => error::to_response(id, error),
    }
}

/// 把一帧应答投进本连接的发送队列。序列化失败也给客户端一帧可读的错误，
/// 不静默丢弃——请求没有回音比报错更难查
pub(crate) async fn send(sink: &WsSink, resp: Response) {
    let text = serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"响应序列化失败"}}"#.to_string()
    });
    let _ = sink.send(Message::Text(text.into())).await;
}
