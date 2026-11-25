//! 接口上传的形状：列文档、打开文档、搜索命中、反链、取块、放资源。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{BlockNode, DocTree};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DocumentSummary {
    pub doc_id: String,
    pub title: String,
    /// 在空间的哪个文件夹里，相对空间根，用斜杠分隔。在根上的是空串。
    pub folder: String,
}

/// 打开一篇文档，或者改完它之后拿到的：整棵树，和这一版的版本号。
///
/// 知识库的空间交回的也是它，线上和内部是同一个类型。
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
