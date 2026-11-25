//! RPC 边界的错误。
//!
//! daemon 各 RPC 处理函数统一返回 AppError，由 ws/handler.rs 的
//! app_error_to_response 翻译成 JSON-RPC 错误码。下层 crate 各有自己的错误类型，
//! 只在这里翻译一次。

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

    /// 调用方读到的版本已经旧了，它要改的东西在它读过之后被别人改过。
    /// 客户端凭这个错误码决定重读，不是当成失败放弃
    #[error("{0} 在你读过之后被别人改过了")]
    VersionConflict(String),

    /// 这个文件夹还没有初始化成工作空间。客户端凭这个错误码提示「在这里初始化」
    #[error("{0}")]
    NotInitialized(String),

    /// 内部错误（数据库异常等）
    #[error("{0}")]
    Internal(String),

    /// WS 分发层：方法名没有对应实现（JSON-RPC -32601）
    #[error("{0}")]
    MethodNotFound(String),
}

// ─── 下层错误的转换 ─────────────────────────────────────────────

/// 工作空间的错误 → 接口错误。
///
/// 「找不到」和「版本旧了」各映射成自己的错误码，客户端凭错误码决定是重读还是放弃。
/// 文件夹不合法、块操作不成立、要打开的地方不是一个文件夹，是调用方给错了参数。
/// 其余是内部错误。
/// 这里不写兜底分支：工作空间多出一种错误时，编译器会逼着在这里给它归类。
impl From<wem_knowledge::workspace::WorkspaceError> for AppError {
    fn from(error: wem_knowledge::workspace::WorkspaceError) -> Self {
        use wem_knowledge::workspace::WorkspaceError as S;
        let text = error.to_string();
        match error {
            S::UnknownDoc(id) => AppError::NotFound(id),
            S::UnknownAsset { asset_id, .. } => AppError::NotFound(asset_id),
            S::Stale { doc_id } => AppError::VersionConflict(doc_id),
            S::NotInitialized { .. } => AppError::NotInitialized(text),
            S::BadFolder { .. } | S::Op { .. } => AppError::BadRequest(text),
            S::OpenRoot { .. } | S::NotAFolder { .. } => AppError::BadRequest(text),
            S::Walk { .. } | S::Package { .. } | S::Index(_) => AppError::Internal(text),
            // 建不了 .wem、写不了它的忽略规则、打不开它的索引库：都是这台机器的事
            S::CreateMeta { .. } | S::WriteIgnore { .. } | S::OpenIndex { .. } => {
                AppError::Internal(text)
            }
        }
    }
}

/// 打开一个工作空间失败 → 接口错误。工作空间自己的错照工作空间的归类，监听不了是这台机器的事。
impl From<crate::knowledge::OpenError> for AppError {
    fn from(error: crate::knowledge::OpenError) -> Self {
        match error {
            crate::knowledge::OpenError::Workspace { source, .. } => AppError::from(*source),
            other => AppError::Internal(other.to_string()),
        }
    }
}

/// 索引的错误 → 接口错误。索引出错是数据库的事，对调用方都是内部错误。
impl From<wem_knowledge::index::IndexError> for AppError {
    fn from(error: wem_knowledge::index::IndexError) -> Self {
        AppError::Internal(error.to_string())
    }
}
