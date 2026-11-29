//! 正文：块树的文本形式——读成块树、写成规范形式、核对结构。
//!
//! 文件里属性平铺在块上，一个块才能只占一行；读的时候收进 props，写的时候摊开，都在这里。
//!
//! 读是宽容的。多余的空白、另一种键序、认不出的键都能读，认不出的键进属性，内容不丢。
//! 写是严格的。同一棵树永远写出同一串字节：一个块占一行，键先写 id 和 type，其余按键名
//! 排序，children 永远在最后。读进来时不合规范的空白和键序，写出来就是规范形式——这是
//! 解析再保存时唯一会变的字节。

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::block::{Block, Blocks, ROOT_KIND};
use crate::document::{Document, Unrecognized};

// ─── 错误 ────────────────────────────────────────────────────────

/// 正文读不懂。
#[derive(Debug, thiserror::Error)]
pub enum BodyError {
    #[error("正文读不懂: {0}")]
    Json(String),
    #[error("根块没有写类型")]
    MissingRootType,
    #[error("根块的类型是 {found}，应该是 doc")]
    RootType { found: String },
    #[error("有一个块的 id 是空的")]
    EmptyId,
    #[error("块 {id} 的类型名是空的")]
    EmptyType { id: String },
    #[error("id {id} 在这篇文档里出现了两次")]
    DuplicateId { id: String },
}

// ─── 读 ──────────────────────────────────────────────────────────

/// 文件里的正文：根块的 ID、标题、属性，和子块。
pub(super) struct Body {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) props: Map<String, Value>,
    pub(super) children: Vec<Block>,
}

/// 文件里根块的形状。根上的 title 和属性与别的块不同，所以单独一个形状。
#[derive(Deserialize)]
struct WireDoc {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(flatten)]
    props: Map<String, Value>,
    #[serde(default)]
    children: Vec<Block>,
}

impl Document {
    /// 从正文读出一篇文档。包里只有正文时才用得上：资源和认不出的部分都空着。
    pub fn from_text(text: &str) -> Result<Document, BodyError> {
        let body = read(text)?;
        Ok(Document::new(
            body.id,
            body.title,
            body.props,
            body.children,
            BTreeMap::new(),
            Unrecognized::default(),
        ))
    }

    /// 正文条目的内容，也就是规范形式的块树。
    pub fn text(&self) -> String {
        text_of(self)
    }
}

/// 读正文，核对结构。
pub(super) fn read(text: &str) -> Result<Body, BodyError> {
    let mut value: Value =
        serde_json::from_str(text).map_err(|error| BodyError::Json(error.to_string()))?;
    take_root_kind(&mut value)?;
    let root: WireDoc =
        serde_json::from_value(value).map_err(|error| BodyError::Json(error.to_string()))?;
    check_ids(&root)?;
    Ok(Body {
        id: root.id,
        title: root.title,
        props: root.props,
        children: root.children,
    })
}

/// 文件里根块的 type 必须写出来且只能是 doc。核对完把它从对象里拿掉：树里不存这个字段，
/// 留着它会当成一个属性写回去，和真正写出来的 type 重名。
fn take_root_kind(value: &mut Value) -> Result<(), BodyError> {
    // 不是对象的值由解析器报，这里没有根块可看
    let Some(root) = value.as_object_mut() else {
        return Ok(());
    };
    match root.remove("type") {
        Some(Value::String(kind)) if kind == ROOT_KIND => Ok(()),
        Some(Value::String(kind)) => Err(BodyError::RootType { found: kind }),
        // 类型写成了数字之类：当成写了别的类型报，值是它的 JSON 写法
        Some(other) => Err(BodyError::RootType {
            found: other.to_string(),
        }),
        None => Err(BodyError::MissingRootType),
    }
}

/// 结构校验：根块和每个块的 id 非空，块的类型名非空，id 在一篇里唯一。
fn check_ids(root: &WireDoc) -> Result<(), BodyError> {
    if root.id.trim().is_empty() {
        return Err(BodyError::EmptyId);
    }
    let mut seen: HashSet<&str> = HashSet::from([root.id.as_str()]);
    for block in Blocks::new(&root.children) {
        if block.id.trim().is_empty() {
            return Err(BodyError::EmptyId);
        }
        if block.block_type.as_str().trim().is_empty() {
            return Err(BodyError::EmptyType {
                id: block.id.clone(),
            });
        }
        if !seen.insert(block.id.as_str()) {
            return Err(BodyError::DuplicateId {
                id: block.id.clone(),
            });
        }
    }
    Ok(())
}

// ─── 规范形式 ────────────────────────────────────────────────────

/// 一个块上除 id、type 之外的字段。文本直接给字符串，属性给 JSON 值。
enum Field<'a> {
    Text(&'a str),
    Value(&'a Value),
}

/// 正文的规范形式：根一块，每个块占一行。
fn text_of(document: &Document) -> String {
    let mut out = String::new();
    let mut fields: Vec<(&str, Field)> = vec![("title", Field::Text(document.title()))];
    fields.extend(
        document
            .props()
            .iter()
            .map(|(key, value)| (key.as_str(), Field::Value(value))),
    );
    write_head(&mut out, document.id(), ROOT_KIND, fields);
    write_children(&mut out, document.blocks(), 0);
    out.push('\n');
    out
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

fn write_children(out: &mut String, children: &[Block], depth: usize) {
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

fn write_node(out: &mut String, node: &Block, depth: usize) {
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
    write_head(out, &node.id, node.block_type.as_str(), fields);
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
    use crate::tests::document;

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
    fn the_canonical_form_writes_the_sample_byte_for_byte() {
        assert_eq!(
            document(SAMPLE).text(),
            SAMPLE,
            "规范形式读进去再写出来，一个字节都不变"
        );
    }

    #[test]
    fn uneven_input_is_printed_in_canonical_form() {
        let uneven = "{ \"type\":\"doc\", \"title\":\"T\", \"id\":\"d1\",\r\n  \"children\":[ {\"content\":\"x\",\"type\":\"paragraph\",\"id\":\"p1\",\"children\":[]}, {\"id\":\"p2\",\"type\":\"code_block\",\"content\":null} ] }";
        assert_eq!(
            document(uneven).text(),
            "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"T\",\"children\":[\n  {\"id\":\"p1\",\"type\":\"paragraph\",\"content\":\"x\"},\n  {\"id\":\"p2\",\"type\":\"code_block\"}\n]}\n"
        );
    }

    #[test]
    fn changing_one_block_changes_only_its_line() {
        let mut document = document(SAMPLE);
        document
            .apply(
                "测试",
                vec![crate::Op::SetContent {
                    id: "20261123120005-q4r5s6t".to_string(),
                    content: "改过了".to_string(),
                    version: 0,
                }],
            )
            .expect("块在文档里，版本是刚读到的");
        let after = document.text();
        let before_lines: Vec<&str> = SAMPLE.lines().collect();
        let after_lines: Vec<&str> = after.lines().collect();
        assert_eq!(before_lines.len(), after_lines.len(), "行数不该变");
        let changed: Vec<usize> = before_lines
            .iter()
            .zip(&after_lines)
            .enumerate()
            .filter_map(|(index, (before, after))| (before != after).then_some(index))
            .collect();
        assert_eq!(changed, vec![5], "只有被改的那一块所在的行变了");
    }

    #[test]
    fn a_nested_props_object_stays_one_property() {
        let text = "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"props\":{\"x\":1},\"children\":[\n  {\"id\":\"h1\",\"type\":\"heading\",\"props\":{\"level\":2}}\n]}\n";
        let document = document(text);
        assert_eq!(
            document.props().get("props"),
            Some(&serde_json::json!({"x": 1})),
            "嵌套的 props 是一个普通属性，不摊平"
        );
        assert_eq!(
            document
                .block("h1")
                .expect("标题在文档里")
                .props
                .get("props"),
            Some(&serde_json::json!({"level": 2}))
        );
        assert_eq!(
            document.text(),
            "{\"id\":\"d1\",\"type\":\"doc\",\"props\":{\"x\":1},\"title\":\"\",\"children\":[\n  {\"id\":\"h1\",\"type\":\"heading\",\"props\":{\"level\":2}}\n]}\n",
            "嵌套的 props 原样写回去，只是一个普通属性"
        );
    }
}
