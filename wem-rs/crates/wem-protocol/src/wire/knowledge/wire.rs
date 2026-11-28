//! 接口上传的形状：工作空间、列文档、打开文档、搜索命中、反链、取块、放资源。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{BlockNode, DocTree};

/// 一个打开着的工作空间：一个文件夹，加它的 .wem 目录。
///
/// id 是 daemon 给这个工作空间发的句柄，下面的方法都带着它。不带文件夹的完整路径，
/// 因为路径在 Windows 上有大小写、分隔符、长路径前缀几种写法，同一个文件夹能写出
/// 几个不同的串。root 是规范之后的路径，给界面显示用。句柄只在这一个 daemon 进程里有效。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceInfo {
    pub id: String,
    pub root: String,
    /// 文件夹的名字，界面上的工作空间列表用它。
    pub name: String,
}

/// workspaces.open 与 workspaces.init 的参数：一个已经存在的文件夹。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspacesOpenParams {
    pub path: String,
}

/// workspaces.open 的返回。这个文件夹已经打开过时，交回的是原来那个句柄。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspacesOpenResult {
    pub workspace: WorkspaceInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspacesListResult {
    pub workspaces: Vec<WorkspaceInfo>,
}

/// workspaces.close 的参数。关掉只是不再打开它，文件夹一个字节不动。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspacesCloseParams {
    pub workspace: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DocumentSummary {
    pub doc_id: String,
    pub title: String,
    /// 在工作空间的哪个文件夹里，相对工作空间根，用斜杠分隔。在根上的是空串。
    pub folder: String,
}

/// 打开一篇文档，或者改完它之后拿到的：整棵树，和这一版的版本号。
///
/// 知识库的工作空间交回的也是它，线上和内部是同一个类型。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct DocumentSnapshot {
    pub document: DocTree,
    /// 这一版的版本号，是这一版正文的哈希。再改这篇文档的时候带上它，
    /// 文档此后被别人改过就会被拒绝。
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SearchHit {
    pub block_id: String,
    pub doc_id: String,
    pub body: String,
}

/// documents.list 的返回：工作空间里的文档清单。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DocumentList {
    pub documents: Vec<DocumentSummary>,
}

/// blocks.search 的返回：命中的块，带回正文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BlockSearch {
    pub hits: Vec<SearchHit>,
}

/// 一条反链：引用方的块，和它所在的文档。body 是引用方那一块的正文，界面直接拿它显示
/// 并把引用处标出来；引用方不是文本块时（比如一个 embed 块）是空串。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Backlink {
    pub block_id: String,
    pub doc_id: String,
    pub doc_title: String,
    pub body: String,
}

/// blocks.refs 的参数：按块查，或者按文档查，二选一。给了文档，指向它本身的引用
/// （document_ref 块和 wem://doc/ 链接）和指向它任意一个块的引用都交回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BlocksRefsParams {
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub block_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub doc_id: Option<String>,
}

/// blocks.refs 的返回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BlocksRefsResult {
    pub refs: Vec<Backlink>,
}

/// blocks.lookup 的一项：一个块，和它在哪篇文档里。找不到的块，doc_id、doc_title 和 block
/// 都是 null。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct BlockLookup {
    pub block_id: String,
    pub doc_id: Option<String>,
    pub doc_title: Option<String>,
    /// 这个块本身，连子块一起。
    pub block: Option<BlockNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BlocksLookupParams {
    pub workspace: String,
    pub block_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct BlocksLookupResult {
    /// 和传入的 ID 一一对应，顺序相同。
    pub blocks: Vec<BlockLookup>,
}

/// assets.put 的参数。data 是资源的字节写成 base64；mime 可以不给，扩展名从内容的
/// 前几个字节认。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AssetsPutParams {
    pub workspace: String,
    pub doc_id: String,
    #[serde(default)]
    #[ts(optional)]
    pub version: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub mime: Option<String>,
    pub data: String,
}

/// assets.put 的返回。资源不进正文，所以快照的版本号和放进之前一样。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct AssetsPutResult {
    pub snapshot: DocumentSnapshot,
    /// 资源的 ID，32 个小写十六进制字符，图片块的 ref 填它。
    pub asset_id: String,
}
