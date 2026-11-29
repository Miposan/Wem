//! 工作空间交回什么：操作失败时的错误，和打开、改动一篇文档的结果。
//!
//! 里面只有知识库自己的类型。线上形状和它的换算在 daemon 的接口层。

use std::path::PathBuf;

use crate::editing::OpError;
use crate::index::IndexError;
use crate::tree::{BlockNode, DocTree};
use crate::wemd::PackageError;

/// 打开一篇文档，或者改完它之后拿到的：整棵树，和这一版的版本号。
///
/// 版本号是这一版正文的哈希。再改这篇文档的时候带上它，文档此后被别人改过就会被拒绝。
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentSnapshot {
    pub document: DocTree,
    pub version: String,
}

/// 按块 ID 取到的一项：一个块，和它在哪篇文档里。找不到的块三样都是 None。
#[derive(Debug, Clone, PartialEq)]
pub struct BlockLookup {
    pub block_id: String,
    pub doc_id: Option<String>,
    pub doc_title: Option<String>,
    /// 这个块本身，连子块一起。
    pub block: Option<BlockNode>,
}

/// 往包里放进一份资源之后交回的：这一版的快照，和资源的 ID。
#[derive(Debug, Clone, PartialEq)]
pub struct AssetsPutResult {
    pub snapshot: DocumentSnapshot,
    pub asset_id: String,
}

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
