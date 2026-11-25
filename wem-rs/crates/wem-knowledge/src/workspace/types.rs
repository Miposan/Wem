//! 工作空间操作失败时交回的错误。daemon 在接口层把它翻译成线上的错误码。

use std::path::PathBuf;

use crate::editing::OpError;
use crate::index::IndexError;
use crate::wemd::PackageError;

/// 工作空间操作失败。
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("读不了 {path}: {source}")]
    Walk {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("打开 {path} 失败: {source}")]
    Package {
        path: String,
        #[source]
        source: PackageError,
    },
    #[error("工作空间里没有 {0} 这篇文档")]
    UnknownDoc(String),
    #[error("{doc_id} 这篇文档里没有 {asset_id} 这个资源")]
    UnknownAsset { doc_id: String, asset_id: String },
    #[error("文件夹 {folder} 不能用：{reason}")]
    BadFolder {
        folder: String,
        reason: &'static str,
    },
    #[error("改 {path} 失败: {source}")]
    Op {
        path: String,
        #[source]
        source: OpError,
    },
    #[error("打不开文件夹 {path}: {source}")]
    OpenRoot {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} 不是一个文件夹")]
    NotAFolder { path: PathBuf },
    #[error("{path} 还没有初始化成工作空间")]
    NotInitialized { path: PathBuf },
    #[error("建不了 {path}: {source}")]
    CreateMeta {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("写不了 {path}: {source}")]
    WriteIgnore {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("打开 {path} 里的索引库失败: {source}")]
    OpenIndex {
        path: PathBuf,
        #[source]
        source: wem_db::DbInitError,
    },
    #[error("{doc_id} 在你读过之后被别人改过了，重读之后再改")]
    Stale { doc_id: String },
    #[error(transparent)]
    Index(#[from] IndexError),
}
