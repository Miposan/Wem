//! 一篇文档：块树的根，和根上的标题与属性。

use serde::Deserialize;

use super::{BlockNode, BlockProps};

/// 一篇文档的块树。根是文档本身，不算块。
///
/// 文件里根块的 type 恒为 doc：写出来是为了和块的形状对得上，是文件格式的常数，不是
/// 这里的数据，所以不占字段。读文件时由 wemd::body 核对。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct DocTree {
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// 根上的属性。
    #[serde(default)]
    pub props: BlockProps,
    #[serde(default)]
    pub children: Vec<BlockNode>,
}

impl DocTree {
    /// 根块在文件里写的类型名。
    pub const KIND: &'static str = "doc";

    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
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
