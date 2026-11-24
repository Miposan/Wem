//! RPC 边界的错误。
//!
//! daemon 各 RPC 处理函数统一返回 AppError，由 ws/handler.rs 的
//! app_error_to_response 翻译成 JSON-RPC 错误码。下层 crate 各有自己的错误类型，
//! 只在这里翻译一次：rusqlite 的错误和知识库的 StoreError。

// ─── 应用错误枚举 ───────────────────────────────────────────────

/// RPC 处理函数统一返回的错误。每个变体都有发出它的地方：搬进 daemon 的私有模块后，
/// 编译器会检查没有人构造的变体，留着就是死代码。
#[derive(Debug, thiserror::Error)]
pub(crate) enum AppError {
    /// 请求参数错误
    #[error("{0}")]
    BadRequest(String),

    /// 资源不存在，携带 ID 方便排查
    #[error("Not found: {0}")]
    NotFound(String),

    /// 内部错误（数据库异常等）
    #[error("{0}")]
    Internal(String),

    /// WS 分发层：方法名没有对应实现（JSON-RPC -32601）
    #[error("{0}")]
    MethodNotFound(String),
}

// ─── 第三方错误自动转换 ─────────────────────────────────────────

/// rusqlite 的错误自动转为 Internal 错误（数据库操作时可直接用 ?）
impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        AppError::Internal(e.to_string())
    }
}

/// 存储层（knowledge）错误 → 应用错误
///
/// 「找不到」类（document / block / parent）映射为 NotFound，其余映射为 Internal。
impl From<wem_knowledge::storage::StoreError> for AppError {
    fn from(e: wem_knowledge::storage::StoreError) -> Self {
        use wem_knowledge::storage::StoreError as S;
        match e {
            S::DocumentNotFound(id) | S::BlockNotFound(id) | S::ParentNotFound(id) => {
                AppError::NotFound(id)
            }
            other => AppError::Internal(other.to_string()),
        }
    }
}
