//! 应答与序列化辅助：解参数、翻译错误、发响应和通知。

use axum::extract::ws::Message;
use serde_json::Value;
use wem_agent::agent::sessions::SnapshotError;
use wem_protocol::jsonrpc::{Id, NotificationRef, Response};

use crate::error::AppError;

use super::connection::WsSink;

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

pub(super) fn app_error_to_response(id: Id, e: AppError) -> Response {
    let (code, msg) = match &e {
        AppError::BadRequest(m) => (wem_protocol::jsonrpc::INVALID_PARAMS, m.clone()),
        AppError::NotFound(m) => (wem_protocol::jsonrpc::NOT_FOUND, format!("未找到: {m}")),
        AppError::VersionConflict(m) => (
            wem_protocol::jsonrpc::VERSION_CONFLICT,
            format!("{m} 在你读过之后被别人改过了，重读之后再改"),
        ),
        AppError::NotInitialized(m) => (wem_protocol::jsonrpc::NOT_INITIALIZED, m.clone()),
        AppError::MethodNotFound(m) => (wem_protocol::jsonrpc::METHOD_NOT_FOUND, m.clone()),
        AppError::Internal(m) => (wem_protocol::jsonrpc::INTERNAL_ERROR, m.clone()),
    };
    Response::error(id, code, msg)
}

/// 读模型查询失败 → AppError（会话域错误枚举在本层翻译成 RPC 语义）。
/// agent_rpc 的 `?` 链与订阅接口手写应答共用这一份映射
pub(crate) fn map_snapshot_error(e: SnapshotError) -> AppError {
    match e {
        SnapshotError::NotFound(m) => AppError::NotFound(m),
        SnapshotError::Storage(m) => AppError::Internal(m),
    }
}

pub(super) async fn reply(sink: &WsSink, resp: Response) {
    let text = serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"响应序列化失败"}}"#.to_string()
    });
    let _ = sink.send(Message::Text(text.into())).await;
}

pub(crate) async fn notify<T: serde::Serialize>(
    sink: &WsSink,
    method: &str,
    params: &T,
) -> SendOutcome {
    // 一次序列化：参数直接内联进通知（此前先 to_value 建 Value 树、再
    // to_string 遍历它——每条通知每连接两遍分配）
    let text = serde_json::to_string(&NotificationRef::new(method, params)).unwrap_or_default();
    // 队列满时等待而不是丢帧：AGENT_EVENT 是增量流，丢一条 = 客户端状态
    // 永久残缺（流式文本截断、工具卡停在半截），而客户端无从察觉。等待把
    // 压力留给本连接自己的转发任务，广播随即落到 RecvError::Lagged——那条
    // 路径已带显式的「重取状态」通知，这是唯一允许的丢数据点。全状态类
    // 通知（metadata）同样安全：它幂等，慢客户端只是晚一点看到
    match sink.send(Message::Text(text.into())).await {
        Ok(()) => SendOutcome::Sent,
        // 写端关闭 = 连接没了：转发任务可以退出
        Err(_) => SendOutcome::Closed,
    }
}

/// 一次推送的结果：送达 / 连接已断（终止转发任务）
pub(crate) enum SendOutcome {
    Sent,
    Closed,
}
