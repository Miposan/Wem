//! 树里的一个块。

use serde::Deserialize;

use super::BlockProps;

/// 树里的一个块。
///
/// 键名和字段名不一致的有两处：block_type 的键是 type，reference 的键是 ref，因为这两个
/// 词在 Rust 里是关键字。没有正文、没有引用的时候，文件里这两个键不出现。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct BlockNode {
    pub id: String,
    /// 类型名，和 BlockType 的名字一致，是 snake_case。
    #[serde(rename = "type")]
    pub block_type: String,
    /// 正文。文本块里是行内 Markdown，代码块、公式块、展示块里是源码。
    #[serde(default)]
    pub content: Option<String>,
    /// 指向资源、别的块或别的文档，用在引用块上。
    #[serde(rename = "ref", default)]
    pub reference: Option<String>,
    /// 类型相关的属性。
    #[serde(default)]
    pub props: BlockProps,
    #[serde(default)]
    pub children: Vec<BlockNode>,
}
