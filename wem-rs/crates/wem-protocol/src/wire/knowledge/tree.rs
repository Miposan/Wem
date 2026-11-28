//! 块树：一篇文档的内容。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::BlockProps;

/// 一篇文档的块树。根是文档本身。
///
/// 它是接口上传送的快照，也是前端拿到的类型，定义只有这一份。
/// 文档包的正文也是这棵树。文件里为了一条只写一个块，把属性平铺在块上，
/// 线上属性收在 props 里，收拢和摊开由读写文件的那一层负责。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct DocTree {
    pub id: String,
    /// 根的类型，恒为 doc。写出来是为了和文件、和块的结构对得上。
    #[serde(rename = "type")]
    #[ts(rename = "type")]
    pub block_type: String,
    #[serde(default)]
    pub title: String,
    /// 根上的属性。
    #[serde(default)]
    #[ts(type = "Record<string, unknown>")]
    pub props: BlockProps,
    #[serde(default)]
    pub children: Vec<BlockNode>,
}

impl DocTree {
    pub const KIND: &'static str = "doc";

    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            block_type: Self::KIND.to_string(),
            title: title.into(),
            props: BlockProps::new(),
            children: Vec::new(),
        }
    }

    /// 父块排在子块前面。
    pub fn blocks(&self) -> impl Iterator<Item = &BlockNode> {
        let mut stack: Vec<&BlockNode> = self.children.iter().rev().collect();
        std::iter::from_fn(move || {
            let node = stack.pop()?;
            stack.extend(node.children.iter().rev());
            Some(node)
        })
    }

    /// 文档根不算块。
    pub fn get(&self, id: &str) -> Option<&BlockNode> {
        self.blocks().find(|node| node.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut BlockNode> {
        find_mut(&mut self.children, id)
    }

    /// 顶层块没有父块，找不到这个块，两种情况都返回 None。
    pub fn parent_of(&self, id: &str) -> Option<&BlockNode> {
        parent_in(&self.children, id)
    }

    /// 块算自己的祖先。
    pub fn contains(&self, ancestor: &str, id: &str) -> bool {
        self.get(ancestor).is_some_and(|root| subtree_has(root, id))
    }
}

/// 树里的一个块。
///
/// 键名和字段名不一致的有两处：block_type 的键是 type，reference 的键是 ref，
/// 因为这两个词在 Rust 里是关键字。没有正文、没有引用的时候，这两个键不出现。
///
/// 改名和可省在 serde 和 ts-rs 两边各写一遍，不是重复。ts-rs 只认得一部分 serde 属性，
/// 碰到不认识的会把那个字段上的 serde 属性整条丢掉，所以不能指望它自己跟过来。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct BlockNode {
    pub id: String,
    /// 类型名，和 BlockType 的名字一致，是 snake_case。
    #[serde(rename = "type")]
    #[ts(rename = "type")]
    pub block_type: String,
    /// 正文。文本块里是行内 Markdown，代码块、公式块、展示块里是源码。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub content: Option<String>,
    /// 指向资源、别的块或别的文档，用在引用块上。
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    #[ts(rename = "ref", optional)]
    pub reference: Option<String>,
    /// 类型相关的属性。
    #[serde(default)]
    #[ts(type = "Record<string, unknown>")]
    pub props: BlockProps,
    #[serde(default)]
    pub children: Vec<BlockNode>,
}

fn find_mut<'a>(nodes: &'a mut [BlockNode], id: &str) -> Option<&'a mut BlockNode> {
    for node in nodes {
        if node.id == id {
            return Some(node);
        }
        if let Some(found) = find_mut(&mut node.children, id) {
            return Some(found);
        }
    }
    None
}

fn parent_in<'a>(nodes: &'a [BlockNode], id: &str) -> Option<&'a BlockNode> {
    nodes
        .iter()
        .find(|node| node.children.iter().any(|child| child.id == id))
        .or_else(|| {
            nodes
                .iter()
                .filter_map(|node| parent_in(&node.children, id))
                .next()
        })
}

fn subtree_has(node: &BlockNode, id: &str) -> bool {
    node.id == id || node.children.iter().any(|child| subtree_has(child, id))
}
