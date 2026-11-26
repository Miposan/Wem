//! 知识库用例的错误：这一层只说「要的东西不存在 / 参数不对 / 版本旧了 / 还没初始化 /
//! 这台机器出问题」，翻成哪个 JSON-RPC 错误码是接入层的事（api/error.rs）。

#[derive(Debug, thiserror::Error)]
pub(crate) enum UseCaseError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    VersionConflict(String),
    #[error("{0}")]
    NotInitialized(String),
    #[error("{0}")]
    Internal(String),
}

impl From<wem_knowledge::workspace::WorkspaceError> for UseCaseError {
    fn from(error: wem_knowledge::workspace::WorkspaceError) -> Self {
        use wem_knowledge::workspace::WorkspaceError as S;
        let text = error.to_string();
        match error {
            S::UnknownDoc(id) => UseCaseError::NotFound(id),
            S::UnknownAsset { asset_id, .. } => UseCaseError::NotFound(asset_id),
            S::Stale { doc_id } => UseCaseError::VersionConflict(doc_id),
            S::NotInitialized { .. } => UseCaseError::NotInitialized(text),
            S::BadFolder { .. } | S::Op { .. } => UseCaseError::BadRequest(text),
            S::OpenRoot { .. } | S::NotAFolder { .. } => UseCaseError::BadRequest(text),
            S::Walk { .. } | S::Package { .. } | S::Index(_) => UseCaseError::Internal(text),
            // 建不了 .wem、写不了它的忽略规则、打不开它的索引库：都是这台机器的事
            S::CreateMeta { .. } | S::WriteIgnore { .. } | S::OpenIndex { .. } => {
                UseCaseError::Internal(text)
            }
        }
    }
}

impl From<crate::knowledge::OpenError> for UseCaseError {
    fn from(error: crate::knowledge::OpenError) -> Self {
        match error {
            crate::knowledge::OpenError::Workspace { source, .. } => UseCaseError::from(*source),
            other => UseCaseError::Internal(other.to_string()),
        }
    }
}

impl From<wem_knowledge::index::IndexError> for UseCaseError {
    fn from(error: wem_knowledge::index::IndexError) -> Self {
        UseCaseError::Internal(error.to_string())
    }
}
