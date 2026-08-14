//! 统一错误处理
//!
//! 提供应用级错误枚举 `AppError`，以及错误码常量。
//! 响应格式 `ApiResponse` 和 handler 辅助函数 `blocking` 见 `crate::dto`。

#[cfg(feature = "http")]
use axum::http::StatusCode;
#[cfg(feature = "http")]
use axum::response::{IntoResponse, Response};

// ─── 错误码常量 ─────────────────────────────────────────────────
// 参考 03-api-rest.md §1 错误码表

/// 请求参数错误（缺少必填字段、格式不对等）
pub const CODE_BAD_REQUEST: i32 = 40001;
/// Block 不存在
pub const CODE_NOT_FOUND: i32 = 40401;
/// 版本冲突（乐观锁：客户端版本与当前版本不一致）
pub const CODE_VERSION_CONFLICT: i32 = 40901;
/// 循环引用（移动 Block 时目标父块是被移动块的后代）
pub const CODE_CYCLE_REFERENCE: i32 = 40902;
/// 内部错误（数据库异常等不可预期错误）
pub const CODE_INTERNAL: i32 = 50001;

// ─── 应用错误枚举 ───────────────────────────────────────────────

/// 所有业务错误的统一枚举
///
/// 每个变体对应一种错误场景，通过 IntoResponse 自动转为 HTTP 响应：
/// - BadRequest      → 400 + code:40001
/// - NotFound        → 404 + code:40401
/// - CycleReference  → 409 + code:40902
/// - Internal        → 500 + code:50001
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// 请求参数错误
    #[error("{0}")]
    BadRequest(String),

    /// Block 不存在，携带 Block ID 方便排查
    #[error("Block not found: {0}")]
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
}

// ─── 错误 → HTTP 响应的转换（仅 `http` feature）─────────────────
//
// impl IntoResponse 必须在 AppError 定义处（孤儿规则），故留在 core；
// 但用 `http` feature 门控，core 默认不依赖 axum，仅 daemon 启用。

/// 让 AppError 能被 Axum 直接作为响应返回
///
/// 核心逻辑：匹配错误类型 → 确定 HTTP 状态码 + 错误码 + 消息 → 组装 JSON
#[cfg(feature = "http")]
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        // 根据错误类型决定 HTTP 状态码和错误码
        // data 统一用 Option<serde_json::Value>，None 表示无额外数据
        let (status, code, msg, data): (_, _, _, Option<serde_json::Value>) = match &self {
            AppError::BadRequest(m) => (
                StatusCode::BAD_REQUEST,
                CODE_BAD_REQUEST,
                m.clone(),
                None,
            ),
            AppError::NotFound(id) => (
                StatusCode::NOT_FOUND,
                CODE_NOT_FOUND,
                format!("Block not found: {}", id),
                None,
            ),
            AppError::VersionConflict(detail) => (
                StatusCode::CONFLICT,
                CODE_VERSION_CONFLICT,
                format!("Version conflict: {}", detail),
                None,
            ),
            AppError::CycleReference => (
                StatusCode::CONFLICT,
                CODE_CYCLE_REFERENCE,
                self.to_string(),
                None,
            ),
            AppError::Internal(m) => {
                tracing::error!("Internal error: {}", m);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    CODE_INTERNAL,
                    "内部错误".to_string(),
                    None,
                )
            }
        };

        // 组装成 { code, msg, data } 的 JSON
        let body = serde_json::json!({
            "code": code,
            "msg": msg,
            "data": data,
        });

        // 返回 (HTTP状态码, JSON响应体)
        (status, axum::Json(body)).into_response()
    }
}

// ─── 第三方错误自动转换 ─────────────────────────────────────────

/// rusqlite 的错误自动转为 Internal 错误
/// 这样在数据库操作时可以用 ? 操作符，不用手动 match
impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        AppError::Internal(e.to_string())
    }
}

/// 存储层（knowledge）错误 → 应用错误。
///
/// 「找不到」类（document / block / parent）映射为 404，其余（Loro / Db）映射为 500。
/// 让 handler / agent 在调用 DocumentService / BlockService 时可直接用 `?`。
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
