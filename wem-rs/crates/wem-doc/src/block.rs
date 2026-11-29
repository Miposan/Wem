//! 一个块：ID、类型、正文、引用、属性、子块；以及按文档顺序走一棵子树。

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

/// 文件里根块的类型名。根块不算块，类型是格式的常数，不占字段。
pub(super) const ROOT_KIND: &str = "doc";

/// 标题级别在属性里的键。
const LEVEL: &str = "level";

/// 块的类型。
///
/// 文件里类型以名字出现。认不出的名字原样收进 Unknown，写回时一字不差：别的版本加了
/// 新类型，我们读不懂也不能把它改掉。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BlockType {
    // 容器：装子块，靠嵌套表达结构
    List,
    ListItem,
    Blockquote,
    Callout,

    // 叶子：有正文，不装子块
    Heading,
    Table,
    Paragraph,
    CodeBlock,
    MathBlock,
    Render,
    ThematicBreak,

    // 引用块：ref 指向别的东西
    Image,
    Audio,
    Video,
    Iframe,
    Embed,
    File,
    DocumentRef,

    /// 认不出的类型名。
    Unknown(String),
}

impl BlockType {
    /// 写进文件、在线上传的都是这个名字。
    pub fn as_str(&self) -> &str {
        match self {
            Self::List => "list",
            Self::ListItem => "list_item",
            Self::Blockquote => "blockquote",
            Self::Callout => "callout",
            Self::Heading => "heading",
            Self::Table => "table",
            Self::Paragraph => "paragraph",
            Self::CodeBlock => "code_block",
            Self::MathBlock => "math_block",
            Self::Render => "render",
            Self::ThematicBreak => "thematic_break",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Iframe => "iframe",
            Self::Embed => "embed",
            Self::File => "file",
            Self::DocumentRef => "document_ref",
            Self::Unknown(name) => name,
        }
    }

    /// 由名字认类型。认不出的名字是 Unknown，不是错误：读不懂的东西照样要能带回去。
    pub fn from_name(name: &str) -> Self {
        match name {
            "list" => Self::List,
            "list_item" => Self::ListItem,
            "blockquote" => Self::Blockquote,
            "callout" => Self::Callout,
            "heading" => Self::Heading,
            "table" => Self::Table,
            "paragraph" => Self::Paragraph,
            "code_block" => Self::CodeBlock,
            "math_block" => Self::MathBlock,
            "render" => Self::Render,
            "thematic_break" => Self::ThematicBreak,
            "image" => Self::Image,
            "audio" => Self::Audio,
            "video" => Self::Video,
            "iframe" => Self::Iframe,
            "embed" => Self::Embed,
            "file" => Self::File,
            "document_ref" => Self::DocumentRef,
            other => Self::Unknown(other.to_string()),
        }
    }
}

impl<'de> Deserialize<'de> for BlockType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from_name(&String::deserialize(deserializer)?))
    }
}

/// 树里的一个块。
///
/// 文件里属性平铺在块上：类型相关的键（标题的 level、代码的 language）和读不懂的键
/// 一样收进 props，写回时再平铺出去。认不出的字段和认不出的类型都原样带着走——别的
/// 版本、别的工具写进来的东西不会因为读一遍就丢。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Block {
    /// 块 ID。一篇文档里唯一，稳定：保存、重开、搬目录之后还是它。
    pub id: String,
    /// 类型名，snake_case。
    #[serde(rename = "type")]
    pub block_type: BlockType,
    /// 正文。文本块是行内 Markdown，代码块、展示块是源码。
    #[serde(default)]
    pub content: Option<String>,
    /// 指向资源哈希、别的块或别的文档。
    #[serde(rename = "ref", default)]
    pub reference: Option<String>,
    /// 类型相关的属性，连同读不懂的键。
    #[serde(flatten)]
    pub props: Map<String, Value>,
    #[serde(default)]
    pub children: Vec<Block>,
    /// 这一块的第几代，改一次加一。只在内存里，不写进文件。
    #[serde(skip)]
    pub revision: u64,
}

impl Block {
    /// 是不是标题块。
    pub fn is_heading(&self) -> bool {
        self.block_type == BlockType::Heading
    }

    /// 标题的级别。只在标题块上有意义：文件里缺 level 或者写成别的类型时是 None。
    pub fn heading_level(&self) -> Option<u8> {
        u8::try_from(self.props.get(LEVEL)?.as_u64()?).ok()
    }
}

/// 前序遍历一组块：父块排在子块前面，兄弟之间按文件里的顺序。
pub struct Blocks<'a> {
    stack: Vec<&'a Block>,
}

impl<'a> Blocks<'a> {
    pub(super) fn new(blocks: &'a [Block]) -> Self {
        Self {
            stack: blocks.iter().rev().collect(),
        }
    }
}

impl<'a> Iterator for Blocks<'a> {
    type Item = &'a Block;

    fn next(&mut self) -> Option<&'a Block> {
        let block = self.stack.pop()?;
        self.stack.extend(block.children.iter().rev());
        Some(block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(json: &str) -> Block {
        serde_json::from_str(json).expect("测试里的块 JSON 是合法的")
    }

    #[test]
    fn a_known_type_name_is_recognised_and_anything_else_is_kept_as_it_is() {
        assert_eq!(
            block(r#"{"id":"b","type":"code_block"}"#).block_type,
            BlockType::CodeBlock
        );
        let unknown = block(r#"{"id":"b","type":"kanban"}"#);
        assert_eq!(unknown.block_type, BlockType::Unknown("kanban".to_string()));
        assert_eq!(unknown.block_type.as_str(), "kanban");
        assert_eq!(BlockType::from_name("kanban").as_str(), "kanban");
    }

    #[test]
    fn keys_we_do_not_know_land_in_the_props_of_their_block() {
        let block =
            block(r#"{"id":"b","type":"heading","content":"一节","level":2,"x-note":{"a":1}}"#);
        assert_eq!(block.content.as_deref(), Some("一节"));
        assert_eq!(block.heading_level(), Some(2));
        assert_eq!(
            block.props.get("x-note"),
            Some(&serde_json::json!({"a": 1}))
        );
    }

    #[test]
    fn a_heading_without_a_usable_level_has_none() {
        assert_eq!(
            block(r#"{"id":"b","type":"heading"}"#).heading_level(),
            None
        );
        assert_eq!(
            block(r#"{"id":"b","type":"heading","level":"2"}"#).heading_level(),
            None
        );
        assert_eq!(
            block(r#"{"id":"b","type":"heading","level":900}"#).heading_level(),
            None
        );
    }

    #[test]
    fn the_walk_puts_a_parent_before_its_children() {
        let parent = block(
            r#"{"id":"l","type":"list","children":[{"id":"a","type":"list_item","children":[{"id":"deep","type":"paragraph"}]},{"id":"b","type":"list_item"}]}"#,
        );
        let ids: Vec<&str> = Blocks::new(std::slice::from_ref(&parent))
            .map(|block| block.id.as_str())
            .collect();
        assert_eq!(ids, vec!["l", "a", "deep", "b"]);
    }
}
