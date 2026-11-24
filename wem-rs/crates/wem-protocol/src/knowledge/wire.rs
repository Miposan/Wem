//! 接口上传的形状：列文档、打开文档、搜索命中。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::DocTree;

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
