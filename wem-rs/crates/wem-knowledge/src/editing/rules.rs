//! 块的类型规则：哪些类型能装子块，每种类型的属性和内容长什么样。
//!
//! 文档包的格式只管结构，读的时候对类型是宽容的，认不出的类型原样保留。
//! 这里是写的时候用的尺子：保存、插入、更新、移动之后，树必须过这一关。
//! 非法组合整个操作拒绝，不替用户改数据：改写用户数据的事要明说。
//!
//! 规则和块模型一致：列表只装列表项；列表项、blockquote、提示块装任意块；
//! 叶子不装任何块；文档根装任意块。

use wem_protocol::knowledge::BlockType;

use crate::wemd::{BlockNode, DocTree};

// ─── 错误 ────────────────────────────────────────────────────────

/// 一个块不符合它的类型该有的样子。
#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    #[error("块 {id} 的类型 {found} 不认识")]
    UnknownType { id: String, found: String },
    #[error("块 {id} 是 {block_type}，这种块不能装子块，它下面有 {count} 个")]
    LeafWithChildren {
        id: String,
        block_type: String,
        count: usize,
    },
    #[error("列表 {id} 里出现了 {found}，列表只能装列表项")]
    ListHoldsItemsOnly { id: String, found: String },
    #[error("块 {id} 是 {block_type}，不能有正文")]
    ContainerWithContent { id: String, block_type: String },
    #[error("块 {id} 是 {block_type}，要用 ref 指向它引用的东西")]
    MissingReference { id: String, block_type: String },
    #[error("块 {id} 是 {block_type}，ref 对它没有意义")]
    UnexpectedReference { id: String, block_type: String },
    #[error("块 {id} 的属性 {key} {problem}")]
    BadProperty {
        id: String,
        key: String,
        problem: String,
    },
}

// ─── 检查 ────────────────────────────────────────────────────────

/// 检查一棵树里的每一个块。结构本身（ID 唯一）由格式库管，这里只管类型规则。
pub fn check(tree: &DocTree) -> Result<(), RuleError> {
    for node in tree.blocks() {
        check_node(node)?;
    }
    Ok(())
}

/// 检查一个块和它的子树。
pub fn check_subtree(node: &BlockNode) -> Result<(), RuleError> {
    check_node(node)?;
    for child in &node.children {
        check_subtree(child)?;
    }
    Ok(())
}

fn check_node(node: &BlockNode) -> Result<(), RuleError> {
    let Some(block_type) = BlockType::from_tag(&node.block_type) else {
        return Err(RuleError::UnknownType {
            id: node.id.clone(),
            found: node.block_type.clone(),
        });
    };
    let kind = block_type.as_str();

    if !block_type.is_structural() && !node.children.is_empty() {
        return Err(RuleError::LeafWithChildren {
            id: node.id.clone(),
            block_type: kind.to_string(),
            count: node.children.len(),
        });
    }
    if block_type == BlockType::List {
        for child in &node.children {
            if child.block_type != BlockType::ListItem.as_str() {
                return Err(RuleError::ListHoldsItemsOnly {
                    id: node.id.clone(),
                    found: child.block_type.clone(),
                });
            }
        }
    }
    if matches!(
        block_type,
        BlockType::List | BlockType::Blockquote | BlockType::ThematicBreak
    ) && node.content.is_some()
    {
        return Err(RuleError::ContainerWithContent {
            id: node.id.clone(),
            block_type: kind.to_string(),
        });
    }
    if block_type.is_reference() {
        if node.reference.as_deref().is_none_or(str::is_empty) {
            return Err(RuleError::MissingReference {
                id: node.id.clone(),
                block_type: kind.to_string(),
            });
        }
    } else if node.reference.is_some() {
        return Err(RuleError::UnexpectedReference {
            id: node.id.clone(),
            block_type: kind.to_string(),
        });
    }

    // 类型参数：在的必须是对的，不在的用默认值
    match block_type {
        BlockType::Heading => integer_between(node, "level", 1, 6)?,
        BlockType::List => {
            boolean(node, "ordered")?;
            boolean(node, "tight")?;
        }
        BlockType::ListItem => boolean(node, "checked")?,
        BlockType::CodeBlock => text(node, "language")?,
        BlockType::Render => {
            text(node, "renderer")?;
            positive_integer(node, "height")?;
        }
        _ => {}
    }
    Ok(())
}

fn positive_integer(node: &BlockNode, key: &str) -> Result<(), RuleError> {
    match node.props.get(key) {
        None => Ok(()),
        Some(value) if value.as_u64().is_some_and(|number| number > 0) => Ok(()),
        Some(value) => Err(RuleError::BadProperty {
            id: node.id.clone(),
            key: key.to_string(),
            problem: format!("应该是正整数，现在是 {value}"),
        }),
    }
}

fn integer_between(node: &BlockNode, key: &str, low: u64, high: u64) -> Result<(), RuleError> {
    let Some(value) = node.props.get(key) else {
        return Ok(());
    };
    match value.as_u64() {
        Some(number) if (low..=high).contains(&number) => Ok(()),
        _ => Err(RuleError::BadProperty {
            id: node.id.clone(),
            key: key.to_string(),
            problem: format!("应该是 {low} 到 {high} 的整数，现在是 {value}"),
        }),
    }
}

fn boolean(node: &BlockNode, key: &str) -> Result<(), RuleError> {
    match node.props.get(key) {
        None | Some(serde_json::Value::Bool(_)) => Ok(()),
        Some(value) => Err(RuleError::BadProperty {
            id: node.id.clone(),
            key: key.to_string(),
            problem: format!("应该是 true 或 false，现在是 {value}"),
        }),
    }
}

fn text(node: &BlockNode, key: &str) -> Result<(), RuleError> {
    match node.props.get(key) {
        None | Some(serde_json::Value::String(_)) => Ok(()),
        Some(value) => Err(RuleError::BadProperty {
            id: node.id.clone(),
            key: key.to_string(),
            problem: format!("应该是一段文字，现在是 {value}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wemd::parse;

    fn tree(children_json: &str) -> DocTree {
        parse(&format!(
            "{{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":{children_json}}}\n"
        ))
        .unwrap()
    }

    fn rejected(children_json: &str) -> RuleError {
        check(&tree(children_json)).expect_err("这棵树应该被拒绝")
    }

    #[test]
    fn the_shapes_the_model_allows_all_pass() {
        let tree = tree(
            r#"[
  {"id":"h1","type":"heading","content":"标题","level":6},
  {"id":"p1","type":"paragraph","content":"正文"},
  {"id":"l1","type":"list","ordered":true,"tight":false,"children":[
    {"id":"i1","type":"list_item","checked":true,"content":"一项","children":[
      {"id":"p2","type":"paragraph"}
    ]}
  ]},
  {"id":"q1","type":"blockquote","children":[{"id":"p3","type":"paragraph"}]},
  {"id":"c1","type":"callout","content":"提示","emoji":"💡","children":[{"id":"k1","type":"code_block","language":"rust"}]},
  {"id":"a1","type":"image","ref":"9f2c7b04d1e6a3c85b0f7d2e4a69c1b3"},
  {"id":"r1","type":"render","content":"{\"type\":\"bar\"}","renderer":"chart","height":320},
  {"id":"r2","type":"render","content":"<svg/>"},
  {"id":"t1","type":"thematic_break"}
]"#,
        );
        check(&tree).unwrap();
    }

    #[test]
    fn leaves_cannot_hold_children() {
        assert!(matches!(
            rejected(r#"[{"id":"p1","type":"paragraph","children":[{"id":"p2","type":"paragraph"}]}]"#),
            RuleError::LeafWithChildren { id, count: 1, .. } if id == "p1"
        ));
    }

    #[test]
    fn a_list_holds_only_list_items() {
        assert!(matches!(
            rejected(r#"[{"id":"l1","type":"list","children":[{"id":"p1","type":"paragraph"}]}]"#),
            RuleError::ListHoldsItemsOnly { id, found } if id == "l1" && found == "paragraph"
        ));
    }

    #[test]
    fn a_reference_block_needs_a_target_and_only_those_have_one() {
        assert!(matches!(
            rejected(r#"[{"id":"a1","type":"image"}]"#),
            RuleError::MissingReference { id, .. } if id == "a1"
        ));
        assert!(matches!(
            rejected(r#"[{"id":"p1","type":"paragraph","ref":"x"}]"#),
            RuleError::UnexpectedReference { id, .. } if id == "p1"
        ));
    }

    #[test]
    fn type_parameters_must_have_the_right_shape() {
        assert!(matches!(
            rejected(r#"[{"id":"h1","type":"heading","level":7}]"#),
            RuleError::BadProperty { key, .. } if key == "level"
        ));
        assert!(matches!(
            rejected(r#"[{"id":"h1","type":"heading","level":"2"}]"#),
            RuleError::BadProperty { key, .. } if key == "level"
        ));
        assert!(matches!(
            rejected(r#"[{"id":"l1","type":"list","ordered":"yes","children":[]}]"#),
            RuleError::BadProperty { key, .. } if key == "ordered"
        ));
        assert!(matches!(
            rejected(r#"[{"id":"k1","type":"code_block","language":1}]"#),
            RuleError::BadProperty { key, .. } if key == "language"
        ));
        assert!(matches!(
            rejected(r#"[{"id":"r1","type":"render","renderer":"chart","height":0}]"#),
            RuleError::BadProperty { key, .. } if key == "height"
        ));
        assert!(matches!(
            rejected(r#"[{"id":"r1","type":"render","height":"300"}]"#),
            RuleError::BadProperty { key, .. } if key == "height"
        ));
        assert!(matches!(
            rejected(r#"[{"id":"r1","type":"render","renderer":1}]"#),
            RuleError::BadProperty { key, .. } if key == "renderer"
        ));
    }

    #[test]
    fn containers_do_not_carry_text_and_unknown_types_are_refused() {
        assert!(matches!(
            rejected(r#"[{"id":"l1","type":"list","content":"不许有"}]"#),
            RuleError::ContainerWithContent { id, .. } if id == "l1"
        ));
        assert!(matches!(
            rejected(r#"[{"id":"x1","type":"scribble"}]"#),
            RuleError::UnknownType { found, .. } if found == "scribble"
        ));
    }
}
