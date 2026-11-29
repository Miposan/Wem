//! 正文：两种块树表示之间的换算，和一棵树合法不合法。
//!
//! 文件里的那份块树（JSON 文本、属性平铺、规范形式）由 wem-doc 负责，这里不解析第二遍。
//! 只剩两件事：把文件里的块树换成知识库的 DocTree（以及反向），和在落盘之前量一棵树——
//! wem-doc 读的时候也查 id，但树是知识库改出来的，写之前得用自己的尺子再查一遍。

use std::collections::{BTreeMap, BTreeSet};

use wem_doc::Unrecognized;

use super::assets::{Asset, AssetId};
use crate::tree::{BlockNode, BlockProps, DocTree};

// ─── 错误 ────────────────────────────────────────────────────────

/// 正文不合法。
#[derive(Debug, thiserror::Error)]
pub enum BodyError {
    #[error("不是合法的 JSON: {0}")]
    Json(String),
    #[error("块 {id} 的 id 是空的")]
    EmptyId { id: String },
    #[error("块 {id} 的类型名是空的")]
    EmptyType { id: String },
    #[error("id {id} 在这篇文档里出现了两次")]
    DuplicateId { id: String },
    #[error("根块没有写类型")]
    MissingRootType,
    #[error("根块的类型是 {found}，应该是 doc")]
    RootType { found: String },
    #[error("{what} {id} 把 {key} 写成了属性，它是正文字段")]
    ReservedKey {
        what: &'static str,
        id: String,
        key: String,
    },
}

// ─── 读写 ────────────────────────────────────────────────────────

/// 把正文读成块树。读完就校验，不合法的树读不出来。
pub fn parse(text: &str) -> Result<DocTree, BodyError> {
    let document = wem_doc::Document::from_text(text).map_err(read_error)?;
    Ok(tree_of(&document))
}

/// 正文的规范形式。写进包里的就是这段文本，索引里的版本号也按它算。
pub fn canonical(tree: &DocTree) -> Result<String, BodyError> {
    let document = document_of(tree, &BTreeMap::new(), &Unrecognized::default())?;
    Ok(document.text())
}

/// wem-doc 报的正文错误，换成知识库的。
pub(super) fn read_error(error: wem_doc::BodyError) -> BodyError {
    match error {
        wem_doc::BodyError::Json(reason) => BodyError::Json(reason),
        wem_doc::BodyError::MissingRootType => BodyError::MissingRootType,
        wem_doc::BodyError::RootType { found } => BodyError::RootType { found },
        // wem-doc 不说是哪一块空了，根块空了更是没有 id 可说
        wem_doc::BodyError::EmptyId => BodyError::EmptyId { id: String::new() },
        wem_doc::BodyError::EmptyType { id } => BodyError::EmptyType { id },
        wem_doc::BodyError::DuplicateId { id } => BodyError::DuplicateId { id },
    }
}

// ─── 两种表示 ────────────────────────────────────────────────────

/// 文件里的块树换成知识库的。认不出的类型按名字带过来，认不出的属性一个不少。
pub(super) fn tree_of(document: &wem_doc::Document) -> DocTree {
    DocTree {
        id: document.id().to_string(),
        title: document.title().to_string(),
        props: document.props().clone(),
        children: document.blocks().iter().map(node_of).collect(),
    }
}

fn node_of(block: &wem_doc::Block) -> BlockNode {
    BlockNode {
        id: block.id.clone(),
        block_type: block.block_type.as_str().to_string(),
        content: block.content.clone(),
        reference: block.reference.clone(),
        props: block.props.clone(),
        children: block.children.iter().map(node_of).collect(),
    }
}

/// 知识库的块树换成文件里的：块、资源和认不出的部分一起。写盘和算正文哈希都从这里走。
///
/// 写之前先校验：不合法的树不写出去，wem-doc 那边收到的树一定是能读回来的。
pub(super) fn document_of(
    tree: &DocTree,
    assets: &BTreeMap<AssetId, Asset>,
    unrecognized: &Unrecognized,
) -> Result<wem_doc::Document, BodyError> {
    validate(tree)?;
    Ok(wem_doc::Document::new(
        tree.id.clone(),
        tree.title.clone(),
        tree.props.clone(),
        tree.children.iter().map(block_of).collect(),
        assets
            .iter()
            .map(|(id, asset)| {
                (
                    file_id(id),
                    wem_doc::Asset {
                        extension: asset.extension.clone(),
                        bytes: asset.bytes.clone(),
                    },
                )
            })
            .collect(),
        unrecognized.clone(),
    ))
}

fn block_of(node: &BlockNode) -> wem_doc::Block {
    wem_doc::Block {
        id: node.id.clone(),
        block_type: wem_doc::BlockType::from_name(&node.block_type),
        content: node.content.clone(),
        reference: node.reference.clone(),
        props: node.props.clone(),
        children: node.children.iter().map(block_of).collect(),
        revision: 0,
    }
}

/// 资源的 ID 在文件里的写法。
fn file_id(id: &AssetId) -> wem_doc::AssetId {
    // 16 个字节写成十六进制正好是 32 个小写字符，wem-doc 认的就是这个形状
    wem_doc::AssetId::from_hex(&id.hex()).expect("资源 ID 的十六进制写法一定是 32 个小写字符")
}

/// 文件里的资源 ID 读成知识库的。
pub(super) fn asset_id(id: &wem_doc::AssetId) -> AssetId {
    AssetId::from_hex(id.as_str()).expect("wem-doc 的资源 ID 只能由 32 个小写十六进制字符建出来")
}

// ─── 校验 ────────────────────────────────────────────────────────

/// 根块上有自己的含义、不能当属性用的键。
const ROOT_RESERVED: [&str; 4] = ["id", "type", "title", "children"];

/// 其余块上有自己的含义、不能当属性用的键。
const RESERVED: [&str; 5] = ["id", "type", "content", "ref", "children"];

/// 校验一棵树：id 和类型名不为空，id 在一篇里唯一，正文字段没有出现在属性里。
/// 根必须是文档，由读文件那一侧核对（见 parse）。
pub fn validate(tree: &DocTree) -> Result<(), BodyError> {
    if tree.id.trim().is_empty() {
        return Err(BodyError::EmptyId { id: String::new() });
    }
    check_props(&tree.props, &ROOT_RESERVED, "根块", &tree.id)?;
    let mut ids = BTreeSet::from([tree.id.clone()]);
    for node in tree.blocks() {
        if node.id.trim().is_empty() {
            return Err(BodyError::EmptyId {
                id: node.id.clone(),
            });
        }
        if node.block_type.trim().is_empty() {
            return Err(BodyError::EmptyType {
                id: node.id.clone(),
            });
        }
        if !ids.insert(node.id.clone()) {
            return Err(BodyError::DuplicateId {
                id: node.id.clone(),
            });
        }
        check_props(&node.props, &RESERVED, "块", &node.id)?;
    }
    Ok(())
}

/// 读的时候正文字段永远不会进属性，所以这一条只会被自己拼出来的树触发：
/// 属性里藏了一个正文字段的名字，写出来就会和真正的字段重名。
fn check_props(
    props: &BlockProps,
    reserved: &[&str],
    what: &'static str,
    id: &str,
) -> Result<(), BodyError> {
    for key in props.keys() {
        if reserved.contains(&key.as_str()) {
            return Err(BodyError::ReservedKey {
                what,
                id: id.to_string(),
                key: key.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 设计稿里的样例，本身就是规范形式
    const SAMPLE: &str = concat!(
        "{\"id\":\"20261123120000-k3v9q2m\",\"type\":\"doc\",\"title\":\"工具系统笔记\",\"children\":[\n",
        "  {\"id\":\"20261123120001-a1b2c3d\",\"type\":\"heading\",\"content\":\"工具系统\",\"level\":1},\n",
        "  {\"id\":\"20261123120002-e4f5g6h\",\"type\":\"paragraph\",\"content\":\"工具来自内置和 MCP 两类，细节见 [存储篇](wem://doc/20261123090000-x7y8z9w)。\"},\n",
        "  {\"id\":\"20261123120003-7h8j9k0\",\"type\":\"render\",\"content\":\"{\\\"type\\\":\\\"bar\\\",\\\"data\\\":[1,2,3]}\",\"height\":300,\"renderer\":\"chart\"},\n",
        "  {\"id\":\"20261123120004-l1m2n3p\",\"type\":\"list\",\"ordered\":false,\"children\":[\n",
        "    {\"id\":\"20261123120005-q4r5s6t\",\"type\":\"list_item\",\"content\":\"第一项\"},\n",
        "    {\"id\":\"20261123120006-u7v8w9x\",\"type\":\"list_item\",\"content\":\"第二项\"}\n",
        "  ]},\n",
        "  {\"id\":\"20261123120008-c4d5e6f\",\"type\":\"image\",\"ref\":\"9f2c7b04d1e6a3c85b0f7d2e4a69c1b3\",\"width\":480}\n",
        "]}\n",
    );

    #[test]
    fn canonical_text_round_trips_byte_for_byte() {
        let tree = parse(SAMPLE).unwrap();
        assert_eq!(canonical(&tree).unwrap(), SAMPLE);
    }

    #[test]
    fn uneven_input_is_printed_in_canonical_form() {
        let uneven = "{ \"type\":\"doc\", \"title\":\"T\", \"id\":\"d1\",\r\n  \"children\":[ {\"content\":\"x\",\"type\":\"paragraph\",\"id\":\"p1\",\"children\":[]}, {\"id\":\"p2\",\"type\":\"code_block\",\"content\":null} ] }";
        let tree = parse(uneven).unwrap();
        assert_eq!(
            canonical(&tree).unwrap(),
            "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"T\",\"children\":[\n  {\"id\":\"p1\",\"type\":\"paragraph\",\"content\":\"x\"},\n  {\"id\":\"p2\",\"type\":\"code_block\"}\n]}\n"
        );
    }

    #[test]
    fn unknown_keys_are_kept_as_properties() {
        let tree = parse(
            "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"T\",\"custom-x\":\"留\",\"children\":[\n  {\"id\":\"p1\",\"type\":\"paragraph\",\"whatever\":1}\n]}\n",
        )
        .unwrap();
        assert_eq!(tree.props.get("custom-x"), Some(&serde_json::json!("留")));
        assert_eq!(
            tree.children[0].props.get("whatever"),
            Some(&serde_json::json!(1))
        );
        assert!(canonical(&tree).unwrap().contains("\"whatever\":1"));
    }

    #[test]
    fn a_nested_props_object_stays_one_property() {
        let tree = parse(
            "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[\n  {\"id\":\"h1\",\"type\":\"heading\",\"props\":{\"level\":2},\"width\":3}\n]}\n",
        )
        .unwrap();
        assert_eq!(
            tree.children[0].props.get("props"),
            Some(&serde_json::json!({"level": 2})),
            "嵌套的 props 是一个普通属性，不摊平进别的属性"
        );
        assert_eq!(
            tree.children[0].props.get("width"),
            Some(&serde_json::json!(3))
        );
        assert!(
            canonical(&tree)
                .unwrap()
                .contains("\"props\":{\"level\":2},\"width\":3")
        );
    }

    #[test]
    fn editing_one_block_changes_only_its_line() {
        let mut tree = parse(SAMPLE).unwrap();
        tree.children[1].content = Some("改过了".to_string());
        let after = canonical(&tree).unwrap();
        let before_lines: Vec<&str> = SAMPLE.lines().collect();
        let after_lines: Vec<&str> = after.lines().collect();
        assert_eq!(before_lines.len(), after_lines.len(), "行数不该变");
        let changed: Vec<usize> = before_lines
            .iter()
            .zip(&after_lines)
            .enumerate()
            .filter_map(|(index, (a, b))| (a != b).then_some(index))
            .collect();
        assert_eq!(changed, vec![2], "只有被改的那一段所在的行变了");
    }

    #[test]
    fn strings_escape_only_what_json_requires() {
        let text = "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[\n  {\"id\":\"p1\",\"type\":\"paragraph\",\"content\":\"引号 \\\" 换行 \\n 中文 𝄞\"}\n]}\n";
        let tree = parse(text).unwrap();
        let printed = canonical(&tree).unwrap();
        assert_eq!(printed, text);
        assert!(printed.contains("中文 𝄞"), "非 ASCII 原样输出");
        assert!(printed.contains("\\\" 换行 \\n"), "引号和换行按 JSON 转义");
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let text = "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[\n  {\"id\":\"p1\",\"type\":\"paragraph\"},\n  {\"id\":\"p1\",\"type\":\"paragraph\"}\n]}\n";
        assert!(matches!(parse(text), Err(BodyError::DuplicateId { .. })));
    }

    #[test]
    fn reserved_keys_cannot_be_written_as_properties() {
        let mut tree = parse("{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\"}").unwrap();
        let mut block = BlockNode {
            id: "p1".to_string(),
            block_type: "paragraph".to_string(),
            content: None,
            reference: None,
            props: BlockProps::new(),
            children: Vec::new(),
        };
        block.props.insert(
            "content".to_string(),
            serde_json::Value::String("藏在属性里".to_string()),
        );
        tree.children.push(block);
        assert!(matches!(
            canonical(&tree),
            Err(BodyError::ReservedKey { key, .. }) if key == "content"
        ));
    }

    #[test]
    fn a_block_needs_an_id_and_a_type() {
        // 缺字段是 JSON 层面的错，由解析器报
        assert!(matches!(
            parse("{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[{\"id\":\"p1\"}]}"),
            Err(BodyError::Json(_))
        ));
        assert!(matches!(
            parse(
                "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[{\"type\":\"paragraph\"}]}"
            ),
            Err(BodyError::Json(_))
        ));
        // 有字段但是空的，是校验的错
        assert!(matches!(
            parse(
                "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[{\"id\":\"  \",\"type\":\"paragraph\"}]}"
            ),
            Err(BodyError::EmptyId { .. })
        ));
        assert!(matches!(
            parse(
                "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[{\"id\":\"p1\",\"type\":\"\"}]}"
            ),
            Err(BodyError::EmptyType { .. })
        ));
    }

    #[test]
    fn the_root_must_be_a_doc() {
        assert!(matches!(
            parse("{\"id\":\"d1\",\"type\":\"paragraph\",\"title\":\"\"}"),
            Err(BodyError::RootType { .. })
        ));
        assert!(matches!(
            parse("{\"id\":\"d1\",\"title\":\"\"}"),
            Err(BodyError::MissingRootType)
        ));
    }

    #[test]
    fn blocks_are_visited_in_reading_order() {
        let tree = parse(SAMPLE).unwrap();
        let ids: Vec<&str> = tree.blocks().map(|node| node.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "20261123120001-a1b2c3d",
                "20261123120002-e4f5g6h",
                "20261123120003-7h8j9k0",
                "20261123120004-l1m2n3p",
                "20261123120005-q4r5s6t",
                "20261123120006-u7v8w9x",
                "20261123120008-c4d5e6f",
            ]
        );
    }

    #[test]
    fn a_block_can_be_found_and_changed_by_id() {
        let mut tree = parse(SAMPLE).unwrap();
        assert!(
            tree.parent_of("20261123120004-l1m2n3p").is_none(),
            "顶层块没有父块"
        );
        assert_eq!(
            tree.parent_of("20261123120005-q4r5s6t").unwrap().id,
            "20261123120004-l1m2n3p"
        );
        assert!(tree.contains("20261123120004-l1m2n3p", "20261123120006-u7v8w9x"));
        assert!(!tree.contains("20261123120004-l1m2n3p", "20261123120002-e4f5g6h"));
        tree.get_mut("20261123120005-q4r5s6t").unwrap().content = Some("改".to_string());
        assert_eq!(
            tree.get("20261123120005-q4r5s6t")
                .unwrap()
                .content
                .as_deref(),
            Some("改")
        );
    }
}
