//! 统一错误处理
//!
//! 提供应用级错误枚举 AppError。daemon 经 WS JSON-RPC，错误由
//! ws.rs 的 app_error_to_response 映射为 JSON-RPC 错误码（不走 HTTP）。

// ─── 应用错误枚举 ───────────────────────────────────────────────

/// 所有业务错误的统一枚举
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// 请求参数错误
    #[error("{0}")]
    BadRequest(String),

    /// 资源不存在，携带 ID 方便排查
    #[error("Not found: {0}")]
    NotFound(String),

    /// 版本冲突（乐观锁失败：当前版本与期望版本不一致）
    #[error("Version conflict: {0}")]
    VersionConflict(String),

    /// 移动操作导致循环引用
    #[error("Cycle reference detected")]
    CycleReference,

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
impl From<crate::knowledge::storage::StoreError> for AppError {
    fn from(e: crate::knowledge::storage::StoreError) -> Self {
        use crate::knowledge::storage::StoreError as S;
        match e {
            S::DocumentNotFound(id) | S::BlockNotFound(id) | S::ParentNotFound(id) => {
                AppError::NotFound(id)
            }
            other => AppError::Internal(other.to_string()),
        }
    }
}
