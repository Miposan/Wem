//! 块操作：在块树上做插入、更新、移动、删除。
//!
//! 每个操作只改内存里的树，不碰文件，也不碰索引。存盘和重建索引是工作空间的事。
//! 操作做完立刻过一遍规则：结构要合法，每个块要符合它的类型。不合规就把树
//! 恢复成操作之前的样子，报错返回。所以一个操作要么整件事做成，要么什么都没发生。
//!
//! 定位一个位置用父块加锚点：挂在哪个父块下面，排在这个父块的哪个孩子前后。
//! 锚点必须是那个父块自己的孩子。找不到锚点，整个操作失败。

use super::change::BlockChange;
use super::position::Position;
use super::rules::{self, RuleError};
use crate::tree::{BlockNode, DocTree};
use crate::wemd::{BodyError, validate};

// ─── 错误 ────────────────────────────────────────────────────────

/// 操作失败。失败之后，树和操作之前一模一样。
#[derive(Debug, thiserror::Error)]
pub enum OpError {
    #[error("找不到块 {0}")]
    BlockNotFound(String),
    #[error("找不到要放进去的父块 {0}")]
    ParentNotFound(String),
    #[error("定位用的块 {anchor} 不是{parent}下面的孩子")]
    AnchorNotHere { anchor: String, parent: String },
    #[error("id {0} 在这篇文档里已经有了")]
    DuplicateId(String),
    #[error("块 {0} 不能放到自己或者自己的子块下面")]
    IntoItself(String),
    #[error(transparent)]
    Doc(#[from] BodyError),
    #[error(transparent)]
    Invalid(#[from] RuleError),
}

// ─── 四个操作 ────────────────────────────────────────────────────

/// 插入一个块，连着它的子树。
pub fn insert(tree: &mut DocTree, at: Position, node: BlockNode) -> Result<(), OpError> {
    if tree.get(&node.id).is_some() {
        return Err(OpError::DuplicateId(node.id));
    }
    let before = tree.clone();
    let outcome = children_of(tree, at.parent.as_deref()).and_then(|siblings| {
        let index = insertion_index(siblings, &at)?;
        siblings.insert(index, node);
        Ok(())
    });
    finish(tree, before, outcome)
}

/// 改一个块的类型、正文、引用和属性。
pub fn update(tree: &mut DocTree, block_id: &str, change: BlockChange) -> Result<(), OpError> {
    let before = tree.clone();
    let outcome = tree
        .get_mut(block_id)
        .ok_or_else(|| OpError::BlockNotFound(block_id.to_string()))
        .map(|node| {
            if let Some(block_type) = change.block_type {
                node.block_type = block_type;
            }
            if let Some(content) = change.content {
                node.content = content;
            }
            if let Some(reference) = change.reference {
                node.reference = reference;
            }
            if let Some(keys) = &change.remove_props {
                for key in keys {
                    node.props.remove(key);
                }
            }
            if let Some(props) = &change.set_props {
                node.props.extend(
                    props
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone())),
                );
            }
        });
    finish(tree, before, outcome)
}

/// 把一个块连着子树挪到另一个位置。
pub fn move_node(tree: &mut DocTree, block_id: &str, to: Position) -> Result<(), OpError> {
    if tree.get(block_id).is_none() {
        return Err(OpError::BlockNotFound(block_id.to_string()));
    }
    // 放到自己或者自己的子块下面会成环；拿自己的子块当锚点同样没有意义
    let target_is_inside = to
        .parent
        .as_deref()
        .is_some_and(|parent| tree.contains(block_id, parent))
        || to
            .after
            .as_deref()
            .is_some_and(|anchor| tree.contains(block_id, anchor))
        || to
            .before
            .as_deref()
            .is_some_and(|anchor| tree.contains(block_id, anchor));
    if target_is_inside {
        return Err(OpError::IntoItself(block_id.to_string()));
    }
    let before = tree.clone();
    // 先摘下来再算位置：锚点如果排在原来位置的后面，摘掉之后它的下标会前移一个
    let outcome = take(tree, block_id).and_then(|node| place(tree, to, node));
    finish(tree, before, outcome)
}

/// 删掉一个块，连着它的子树。
pub fn delete(tree: &mut DocTree, block_id: &str) -> Result<(), OpError> {
    let before = tree.clone();
    let outcome = take(tree, block_id).map(|_| ());
    finish(tree, before, outcome)
}

// ─── 内部 ────────────────────────────────────────────────────────

/// 收尾。操作做成了，就过一遍规则；做砸了，或者规则不答应，都把树恢复成之前的样子。
///
/// 摘下来、放回去这类步骤一旦动了树，之后不管哪一步出错都必须经过这里，
/// 否则失败的操作会在树上留下半个结果。
fn finish(
    tree: &mut DocTree,
    before: DocTree,
    outcome: Result<(), OpError>,
) -> Result<(), OpError> {
    let outcome = outcome
        .and_then(|_| validate(tree).map_err(OpError::Doc))
        .and_then(|_| rules::check(tree).map_err(OpError::Invalid));
    if let Err(error) = outcome {
        *tree = before;
        return Err(error);
    }
    Ok(())
}

/// 把摘下来的块放到目标位置。
fn place(tree: &mut DocTree, to: Position, node: BlockNode) -> Result<(), OpError> {
    let siblings = children_of(tree, to.parent.as_deref())?;
    let index = insertion_index(siblings, &to)?;
    siblings.insert(index, node);
    Ok(())
}

/// 一个父块的孩子列表。父块不给就是文档根。
fn children_of<'a>(
    tree: &'a mut DocTree,
    parent: Option<&str>,
) -> Result<&'a mut Vec<BlockNode>, OpError> {
    match parent {
        None => Ok(&mut tree.children),
        Some(id) => tree
            .get_mut(id)
            .map(|node| &mut node.children)
            .ok_or_else(|| OpError::ParentNotFound(id.to_string())),
    }
}

/// 在一群兄弟里算出插入的位置，同时确认锚点确实是这群兄弟里的一个。
fn insertion_index(siblings: &[BlockNode], at: &Position) -> Result<usize, OpError> {
    let parent = at.parent.clone().unwrap_or_else(|| "文档根".to_string());
    let anchor = at.after.as_deref().or(at.before.as_deref());
    let Some(anchor) = anchor else {
        return Ok(siblings.len());
    };
    let index =
        siblings
            .iter()
            .position(|node| node.id == anchor)
            .ok_or(OpError::AnchorNotHere {
                anchor: anchor.to_string(),
                parent,
            })?;
    Ok(if at.after.is_some() { index + 1 } else { index })
}

/// 从它的父块下面摘下一个块，连着子树一起交还。
fn take(tree: &mut DocTree, id: &str) -> Result<BlockNode, OpError> {
    // 先把父块的 id 复制出来：查它要借树，接着改树也要借树，两个借用不能同时存在
    let parent = tree.parent_of(id).map(|node| node.id.clone());
    let siblings = children_of(tree, parent.as_deref())?;
    let index = siblings
        .iter()
        .position(|node| node.id == id)
        .ok_or_else(|| OpError::BlockNotFound(id.to_string()))?;
    Ok(siblings.remove(index))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::BlockProps;
    use crate::wemd::{canonical, parse};

    /// 两个段落，中间一个两项的列表；第二项下面还挂着一个段落
    fn sample() -> DocTree {
        parse(
            "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[\n  {\"id\":\"p1\",\"type\":\"paragraph\",\"content\":\"一\"},\n  {\"id\":\"l1\",\"type\":\"list\",\"children\":[\n    {\"id\":\"i1\",\"type\":\"list_item\",\"content\":\"项一\"},\n    {\"id\":\"i2\",\"type\":\"list_item\",\"content\":\"项二\",\"children\":[\n      {\"id\":\"p3\",\"type\":\"paragraph\",\"content\":\"项二里的段落\"}\n    ]}\n  ]},\n  {\"id\":\"p2\",\"type\":\"paragraph\",\"content\":\"二\"}\n]}\n",
        )
        .unwrap()
    }

    fn paragraph(id: &str, content: &str) -> BlockNode {
        BlockNode {
            id: id.to_string(),
            block_type: "paragraph".to_string(),
            content: Some(content.to_string()),
            reference: None,
            props: BlockProps::new(),
            children: Vec::new(),
        }
    }

    fn list_item(id: &str) -> BlockNode {
        BlockNode {
            block_type: "list_item".to_string(),
            ..paragraph(id, "")
        }
    }

    fn ids(tree: &DocTree) -> Vec<String> {
        tree.blocks().map(|node| node.id.clone()).collect()
    }

    /// 做一个应当失败的操作，确认树一个字节都没变，把错误交回来
    fn refused(
        tree: &mut DocTree,
        operation: impl FnOnce(&mut DocTree) -> Result<(), OpError>,
    ) -> OpError {
        let before = canonical(tree).unwrap();
        let error = operation(tree).expect_err("这个操作应该被拒绝");
        assert_eq!(canonical(tree).unwrap(), before, "失败之后树不该变");
        error
    }

    #[test]
    fn a_block_can_be_put_at_the_end_in_the_middle_or_inside_another() {
        let mut tree = sample();
        insert(&mut tree, Position::default(), paragraph("n1", "末尾")).unwrap();
        insert(
            &mut tree,
            Position {
                after: Some("p1".into()),
                ..Position::default()
            },
            paragraph("n2", "一之后"),
        )
        .unwrap();
        insert(
            &mut tree,
            Position {
                before: Some("l1".into()),
                ..Position::default()
            },
            paragraph("n3", "列表之前"),
        )
        .unwrap();
        insert(
            &mut tree,
            Position {
                parent: Some("l1".into()),
                after: Some("i1".into()),
                before: None,
            },
            list_item("n4"),
        )
        .unwrap();
        assert_eq!(
            ids(&tree),
            ["p1", "n2", "n3", "l1", "i1", "n4", "i2", "p3", "p2", "n1"].map(String::from)
        );
    }

    #[test]
    fn a_missing_anchor_or_a_duplicate_id_changes_nothing() {
        let mut tree = sample();
        assert!(matches!(
            refused(&mut tree, |tree| insert(
                tree,
                Position { after: Some("没有这个块".into()), ..Position::default() },
                paragraph("n1", "")
            )),
            OpError::AnchorNotHere { anchor, parent } if anchor == "没有这个块" && parent == "文档根"
        ));
        // 锚点在别的父块下面，也不行
        assert!(matches!(
            refused(&mut tree, |tree| insert(
                tree,
                Position { parent: Some("l1".into()), after: Some("p1".into()), before: None },
                list_item("n1")
            )),
            OpError::AnchorNotHere { parent, .. } if parent == "l1"
        ));
        assert!(matches!(
            refused(&mut tree, |tree| insert(
                tree,
                Position::default(),
                paragraph("p1", "重复的 id")
            )),
            OpError::DuplicateId(id) if id == "p1"
        ));
        assert!(matches!(
            refused(&mut tree, |tree| insert(
                tree,
                Position { parent: Some("没有这个父块".into()), ..Position::default() },
                paragraph("n1", "")
            )),
            OpError::ParentNotFound(parent) if parent == "没有这个父块"
        ));
    }

    #[test]
    fn the_rules_refuse_what_the_model_does_not_allow() {
        let mut tree = sample();
        // 列表里只能放列表项
        assert!(matches!(
            refused(&mut tree, |tree| insert(
                tree,
                Position {
                    parent: Some("l1".into()),
                    ..Position::default()
                },
                paragraph("n1", "")
            )),
            OpError::Invalid(RuleError::ListHoldsItemsOnly { .. })
        ));
        // 叶子不能装子块
        let mut under_leaf = paragraph("n1", "");
        under_leaf.children = vec![paragraph("n2", "")];
        assert!(matches!(
            refused(&mut tree, |tree| insert(
                tree,
                Position::default(),
                under_leaf
            )),
            OpError::Invalid(RuleError::LeafWithChildren { .. })
        ));
        // 子树里藏着文档里已有的 id
        let mut nested = paragraph("n1", "");
        nested.children = vec![list_item("p3")];
        assert!(matches!(
            refused(&mut tree, |tree| insert(tree, Position::default(), nested)),
            OpError::Doc(BodyError::DuplicateId { .. })
        ));
    }

    #[test]
    fn update_changes_only_what_it_was_asked_to() {
        let mut tree = sample();
        update(
            &mut tree,
            "p1",
            BlockChange {
                content: Some(Some("改过的正文".into())),
                ..BlockChange::default()
            },
        )
        .unwrap();
        assert_eq!(
            tree.get("p1").unwrap().content.as_deref(),
            Some("改过的正文")
        );

        update(
            &mut tree,
            "p1",
            BlockChange {
                block_type: Some("heading".into()),
                set_props: Some(serde_json::from_str(r#"{"level":2,"custom-x":"留"}"#).unwrap()),
                ..BlockChange::default()
            },
        )
        .unwrap();
        let heading = tree.get("p1").unwrap();
        assert_eq!(heading.block_type, "heading");
        assert_eq!(heading.props.get("level"), Some(&serde_json::json!(2)));

        update(
            &mut tree,
            "p1",
            BlockChange {
                remove_props: Some(vec!["custom-x".into()]),
                content: Some(None),
                ..BlockChange::default()
            },
        )
        .unwrap();
        let heading = tree.get("p1").unwrap();
        assert!(heading.props.get("custom-x").is_none());
        assert!(heading.content.is_none(), "给了 None 就是清掉");
    }

    #[test]
    fn an_update_that_breaks_the_rules_is_refused() {
        let mut tree = sample();
        // 列表带着孩子，不能改成段落
        assert!(matches!(
            refused(&mut tree, |tree| update(
                tree,
                "l1",
                BlockChange {
                    block_type: Some("paragraph".into()),
                    ..BlockChange::default()
                }
            )),
            OpError::Invalid(RuleError::LeafWithChildren { .. })
        ));
        // 标题的级别必须是 1 到 6
        assert!(matches!(
            refused(&mut tree, |tree| update(
                tree,
                "p1",
                BlockChange {
                    block_type: Some("heading".into()),
                    set_props: Some(serde_json::from_str(r#"{"level":9}"#).unwrap()),
                    ..BlockChange::default()
                }
            )),
            OpError::Invalid(RuleError::BadProperty { .. })
        ));
        assert!(matches!(
            refused(&mut tree, |tree| update(tree, "没有这个块", BlockChange::default())),
            OpError::BlockNotFound(id) if id == "没有这个块"
        ));
    }

    #[test]
    fn a_block_moves_within_its_level_in_and_out_of_a_parent() {
        let mut tree = sample();
        // 排到后面的兄弟之后：先摘下来，锚点的位置要按摘掉之后算
        move_node(
            &mut tree,
            "p1",
            Position {
                after: Some("p2".into()),
                ..Position::default()
            },
        )
        .unwrap();
        assert_eq!(
            ids(&tree),
            ["l1", "i1", "i2", "p3", "p2", "p1"].map(String::from)
        );

        // 段落进不了列表，先改成列表项
        assert!(matches!(
            refused(&mut tree, |tree| move_node(
                tree,
                "p2",
                Position {
                    parent: Some("l1".into()),
                    before: Some("i1".into()),
                    after: None
                }
            )),
            OpError::Invalid(RuleError::ListHoldsItemsOnly { .. })
        ));
        update(
            &mut tree,
            "p2",
            BlockChange {
                block_type: Some("list_item".into()),
                ..BlockChange::default()
            },
        )
        .unwrap();
        move_node(
            &mut tree,
            "p2",
            Position {
                parent: Some("l1".into()),
                before: Some("i1".into()),
                after: None,
            },
        )
        .unwrap();
        assert_eq!(tree.parent_of("p2").unwrap().id, "l1");
        assert_eq!(
            ids(&tree),
            ["l1", "p2", "i1", "i2", "p3", "p1"].map(String::from)
        );

        // 带着子树出来，回到文档根
        move_node(&mut tree, "i2", Position::default()).unwrap();
        assert!(tree.parent_of("i2").is_none());
        assert_eq!(tree.parent_of("p3").unwrap().id, "i2");
    }

    #[test]
    fn a_block_cannot_move_under_itself_and_a_missing_anchor_changes_nothing() {
        let mut tree = sample();
        assert!(matches!(
            refused(&mut tree, |tree| move_node(
                tree,
                "i2",
                Position { parent: Some("p3".into()), ..Position::default() }
            )),
            OpError::IntoItself(id) if id == "i2"
        ));
        assert!(matches!(
            refused(&mut tree, |tree| move_node(
                tree,
                "i2",
                Position { after: Some("p3".into()), ..Position::default() }
            )),
            OpError::IntoItself(id) if id == "i2"
        ));
        assert!(matches!(
            refused(&mut tree, |tree| move_node(
                tree,
                "p1",
                Position {
                    after: Some("没有这个块".into()),
                    ..Position::default()
                }
            )),
            OpError::AnchorNotHere { .. }
        ));
    }

    #[test]
    fn delete_takes_the_whole_subtree() {
        let mut tree = sample();
        delete(&mut tree, "i2").unwrap();
        assert_eq!(ids(&tree), vec!["p1", "l1", "i1", "p2"]);
        assert!(matches!(
            refused(&mut tree, |tree| delete(tree, "p3")),
            OpError::BlockNotFound(id) if id == "p3"
        ));
    }
}
