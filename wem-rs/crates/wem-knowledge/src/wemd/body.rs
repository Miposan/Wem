//! 文档包的正文：一棵块树的规范 JSON。
//!
//! 块树本身（DocTree、BlockNode）定义在协议里，这里只有三件事：把正文读成树、把树写成
//! 规范形式、检查一棵树是否合法。
//!
//! 文件和线用的是同一棵树，只有一处不同：文件里属性平铺在块上，一个块才能只占一行；
//! 线上属性收在 props 里。读的时候收拢，写的时候摊开，都在这里做。
//!
//! 读是宽容的。输入不必是规范形式，多余的白、另一种键序、认不出的键都能读，
//! 认不出的键进属性，内容不丢。
//! 写是严格的。先校验，同一棵树永远写出同一串字节：一个块占一行，键先写 id 和 type，
//! 其余按键名排序，children 永远在最后。
//!
//! 这里只管结构：ID 是否唯一、正文字段有没有被写进属性。某个块类型该有哪些必填属性，
//! 是另一把尺子（rules）的事，写的时候才用。
//!
//! 同一个对象里写了两个相同的键，按 JSON 的惯例后一个生效。

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use wem_protocol::wire::knowledge::{BlockNode, BlockProps, DocTree};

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
    #[error("根块的类型是 {found}，应该是 doc")]
    RootType { found: String },
    #[error("{what} {id} 把 {key} 写成了属性，它是正文字段")]
    ReservedKey {
        what: &'static str,
        id: String,
        key: String,
    },
}

// ─── 读 ──────────────────────────────────────────────────────────

/// 把正文读成块树。读完就校验，不合法的树读不出来。
pub fn parse(text: &str) -> Result<DocTree, BodyError> {
    let mut value: Value =
        serde_json::from_str(text).map_err(|error| BodyError::Json(error.to_string()))?;
    nest_props(&mut value, true);
    let tree: DocTree =
        serde_json::from_value(value).map_err(|error| BodyError::Json(error.to_string()))?;
    validate(&tree)?;
    Ok(tree)
}

/// 把一个块上平铺的属性收进 props。根和其余块认得的正文字段不同，由 root 区分。
/// 不是对象的值原样留着，由解析器去报错。
///
/// 文件里已经写成嵌套 props 的也认：那是线的形状，照着它手写文件的人不该因此丢属性。
/// 两处都写了同一个属性时，平铺的在后，以它为准。
fn nest_props(value: &mut Value, root: bool) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    let reserved = if root {
        ROOT_RESERVED.as_slice()
    } else {
        RESERVED.as_slice()
    };
    let mut props: Map<String, Value> = match object.remove("props") {
        Some(Value::Object(map)) => map,
        Some(other) => Map::from_iter([("props".to_string(), other)]),
        None => Map::new(),
    };
    let loose: Vec<String> = object
        .keys()
        .filter(|key| !reserved.contains(&key.as_str()))
        .cloned()
        .collect();
    for key in loose {
        if let Some(value) = object.remove(&key) {
            props.insert(key, value);
        }
    }
    if !props.is_empty() {
        object.insert("props".to_string(), Value::Object(props));
    }
    if let Some(Value::Array(children)) = object.get_mut("children") {
        for child in children {
            nest_props(child, false);
        }
    }
}

// ─── 校验 ────────────────────────────────────────────────────────

/// 根块上有自己的含义、不能当属性用的键。
const ROOT_RESERVED: [&str; 4] = ["id", "type", "title", "children"];

/// 其余块上有自己的含义、不能当属性用的键。
const RESERVED: [&str; 5] = ["id", "type", "content", "ref", "children"];

/// 校验一棵树：根是文档，id 和类型名不为空，id 在一篇里唯一，正文字段没有出现在属性里。
pub fn validate(tree: &DocTree) -> Result<(), BodyError> {
    if tree.block_type != DocTree::KIND {
        return Err(BodyError::RootType {
            found: tree.block_type.clone(),
        });
    }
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

// ─── 规范打印 ────────────────────────────────────────────────────

/// 一个块上除 id、type 之外的字段。文本直接给字符串，属性给 JSON 值。
enum Field<'a> {
    Text(&'a str),
    Value(&'a Value),
}

/// 按规范形式打印正文。打印前先校验，不合法的树不打印。
pub fn canonical(tree: &DocTree) -> Result<String, BodyError> {
    validate(tree)?;
    let mut out = String::new();
    let mut fields: Vec<(&str, Field)> = vec![("title", Field::Text(&tree.title))];
    fields.extend(
        tree.props
            .iter()
            .map(|(key, value)| (key.as_str(), Field::Value(value))),
    );
    write_head(&mut out, &tree.id, DocTree::KIND, fields);
    write_children(&mut out, &tree.children, 0);
    out.push('\n');
    Ok(out)
}

fn write_head(out: &mut String, id: &str, block_type: &str, mut fields: Vec<(&str, Field)>) {
    out.push_str("{\"id\":");
    out.push_str(&json_string(id));
    out.push_str(",\"type\":");
    out.push_str(&json_string(block_type));
    fields.sort_by(|a, b| a.0.cmp(b.0));
    for (key, field) in fields {
        out.push(',');
        out.push_str(&json_string(key));
        out.push(':');
        match field {
            Field::Text(text) => out.push_str(&json_string(text)),
            Field::Value(value) => out.push_str(&json_value(value)),
        }
    }
}

fn write_children(out: &mut String, children: &[BlockNode], depth: usize) {
    if children.is_empty() {
        out.push('}');
        return;
    }
    out.push_str(",\"children\":[\n");
    for (index, child) in children.iter().enumerate() {
        write_node(out, child, depth + 1);
        out.push_str(if index + 1 == children.len() {
            "\n"
        } else {
            ",\n"
        });
    }
    for _ in 0..depth {
        out.push_str("  ");
    }
    out.push_str("]}");
}

fn write_node(out: &mut String, node: &BlockNode, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
    let mut fields: Vec<(&str, Field)> = Vec::new();
    if let Some(content) = node.content.as_deref() {
        fields.push(("content", Field::Text(content)));
    }
    if let Some(reference) = node.reference.as_deref() {
        fields.push(("ref", Field::Text(reference)));
    }
    fields.extend(
        node.props
            .iter()
            .map(|(key, value)| (key.as_str(), Field::Value(value))),
    );
    write_head(out, &node.id, &node.block_type, fields);
    write_children(out, &node.children, depth);
}

/// 字符串只转义 JSON 必须转义的字符，中文原样输出。
fn json_string(text: &str) -> String {
    // 写进内存字符串不会出错
    serde_json::to_string(text).expect("序列化字符串不会失败")
}

fn json_value(value: &Value) -> String {
    // 写进内存字符串不会出错
    serde_json::to_string(value).expect("序列化 JSON 值不会失败")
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
    fn a_nested_props_object_in_a_file_is_understood() {
        let tree = parse(
            "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[\n  {\"id\":\"h1\",\"type\":\"heading\",\"props\":{\"level\":2},\"width\":3}\n]}\n",
        )
        .unwrap();
        assert_eq!(
            tree.children[0].props.get("level"),
            Some(&serde_json::json!(2))
        );
        assert_eq!(
            tree.children[0].props.get("width"),
            Some(&serde_json::json!(3))
        );
        assert!(
            canonical(&tree)
                .unwrap()
                .contains("\"level\":2,\"width\":3")
        );
    }

    #[test]
    fn the_wire_shape_nests_properties() {
        let value = serde_json::to_value(parse(SAMPLE).unwrap()).unwrap();
        let render = &value["children"][2];
        assert_eq!(render["type"], "render");
        assert_eq!(render["props"]["renderer"], "chart", "属性收在 props 里");
        assert!(render.get("renderer").is_none(), "属性不散在块上");
        assert_eq!(
            render["children"],
            serde_json::json!([]),
            "没有孩子也带着空数组"
        );
        let image = &value["children"][4];
        assert!(
            image["ref"].as_str().unwrap().starts_with("9f2c"),
            "引用的键是 ref"
        );
        assert!(image.get("content").is_none(), "没有正文的块不带 content");
        assert!(image.get("reference").is_none());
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
