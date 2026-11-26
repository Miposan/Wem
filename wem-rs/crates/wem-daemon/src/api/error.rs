//! 领域错误 ↔ JSON-RPC 错误码：全 crate 唯一的翻译处。
//!
//! 下层的每种错误先归到 AppError 的六个语义类，再由 to_response 换成协议错误码。
//! 客户端凭错误码决定下一步（NotFound 是重新找，VersionConflict 是重读之后再改，
//! NotInitialized 是提示「在这里初始化」），所以这条链只此一份。

use wem_protocol::jsonrpc::{Id, Response};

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
/// 打开一个工作空间失败 → 接口错误。工作空间自己的错照工作空间的归类，监听不了是这台机器的事。
/// 索引的错误 → 接口错误。索引出错是数据库的事，对调用方都是内部错误。
/// 知识库用例的错误 → 接口错误：一一对应，语义与文案原样传递。
/// 用例层只说「不存在 / 参数不对 / 版本旧了 / 还没初始化 / 这台机器出问题」，
/// 翻成哪个 JSON-RPC 错误码是这一层的事。
impl From<crate::knowledge::UseCaseError> for AppError {
    fn from(error: crate::knowledge::UseCaseError) -> Self {
        match error {
            crate::knowledge::UseCaseError::BadRequest(m) => AppError::BadRequest(m),
            crate::knowledge::UseCaseError::NotFound(m) => AppError::NotFound(m),
            crate::knowledge::UseCaseError::VersionConflict(m) => AppError::VersionConflict(m),
            crate::knowledge::UseCaseError::NotInitialized(m) => AppError::NotInitialized(m),
            crate::knowledge::UseCaseError::Internal(m) => AppError::Internal(m),
        }
    }
}

/// 打开工作空间失败 → 接口错误（接入层直接用这个错误的只有 workspaces 那几个方法）。
impl From<crate::knowledge::OpenError> for AppError {
    fn from(error: crate::knowledge::OpenError) -> Self {
        AppError::from(crate::knowledge::UseCaseError::from(error))
    }
}

/// 读模型查询失败 → 接口错误（会话域的错误枚举在这里翻译成 RPC 语义）。
/// 历史与上下文两个接口的 ? 链走它。
pub(crate) fn map_snapshot_error(e: wem_agent::agent::sessions::SnapshotError) -> AppError {
    match e {
        wem_agent::agent::sessions::SnapshotError::NotFound(m) => AppError::NotFound(m),
        wem_agent::agent::sessions::SnapshotError::Storage(m) => AppError::Internal(m),
    }
}

/// 接口错误 → JSON-RPC 错误应答（错误码与文案的唯一出处）
pub(crate) fn to_response(id: Id, e: AppError) -> Response {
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
