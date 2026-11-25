//! 块的类型：一篇文档里能出现哪些块，每个类型属于哪一族。

use serde::{Deserialize, Serialize};

/// 一个块的属性。类型相关，不同类型的键不同，值可以是数字、布尔、字符串或对象。
///
/// 标题的 level、代码块的 language、列表的 ordered、列表项的 checked 都住在这里。
/// 书签、标签、名字、备注也是这里的键，是留给界面用的保留键。
pub type BlockProps = serde_json::Map<String, serde_json::Value>;

/// 块的类型。分三族：容器、叶子、引用块。
///
/// 类型是纯枚举，类型自己的参数放在块的 props 里，所以换类型不用动属性。
///
/// 文档不在这里。文档是树的根，指向别的文档用 document_ref 块。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockType {
    // ─── 容器：装子块，靠嵌套表达结构 ────────────────────────────
    /// ordered 和 tight 在 props 里。
    List,
    /// checked 在 props 里，有它才是任务项。
    ListItem,
    Blockquote,
    Callout,

    // ─── 叶子：有正文，不装子块 ──────────────────────────────────
    /// content 是标题文本，level 在 props 里。
    ///
    /// 标题不是容器。它管辖哪几个块，由标题的级别序列算出来：从它到下一个级别
    /// 不比它深的标题为止。给它装子块的话，折叠一节和挪动一段内容都要搬子树。
    Heading,
    /// content 是 Markdown 表格源码，不拆成行和单元格。
    Table,
    Paragraph,
    /// content 是代码，language 在 props 里。
    CodeBlock,
    /// content 是 LaTeX。
    MathBlock,
    /// content 是源码，由前端按 renderer 画出来，图表和可交互的动画是这类。
    /// renderer 和 height 在 props 里。
    Render,
    ThematicBreak,

    // ─── 引用块：ref 字段指向别的东西 ────────────────────────────
    /// ref 是资源的哈希。
    Image,
    /// ref 是资源的哈希。
    Audio,
    /// ref 是资源的哈希。
    Video,
    /// ref 是网址。
    Iframe,
    /// ref 是被嵌入的块的 ID。
    Embed,
    /// ref 是资源的哈希。
    File,
    /// ref 是文档的 ID。
    DocumentRef,
}

impl BlockType {
    /// 容器能装子块，自己没有正文。
    pub fn is_structural(self) -> bool {
        matches!(
            self,
            Self::List | Self::ListItem | Self::Blockquote | Self::Callout
        )
    }

    /// 叶子有正文，不装子块。标题和表格也在这一族，理由见它们的说明。
    pub fn is_leaf(self) -> bool {
        matches!(
            self,
            Self::Heading
                | Self::Table
                | Self::Paragraph
                | Self::CodeBlock
                | Self::MathBlock
                | Self::Render
                | Self::ThematicBreak
        )
    }

    /// 引用块的 ref 字段必须指向别的东西。
    pub fn is_reference(self) -> bool {
        matches!(
            self,
            Self::Image
                | Self::Audio
                | Self::Video
                | Self::Iframe
                | Self::Embed
                | Self::File
                | Self::DocumentRef
        )
    }

    /// 正文是行内 Markdown 的类型。链接从这些正文里抽出来建反向索引，
    /// 全文检索也只收这些。代码块和公式块的正文是源码，不进。
    /// 列表项和提示块是容器，但自己带一段文本，所以在这里。
    pub fn is_text(self) -> bool {
        matches!(
            self,
            Self::Heading | Self::Table | Self::Paragraph | Self::ListItem | Self::Callout
        )
    }

    /// 写进文件、在线上传的都是这个名字。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Heading => "heading",
            Self::List => "list",
            Self::ListItem => "list_item",
            Self::Blockquote => "blockquote",
            Self::Callout => "callout",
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
        }
    }

    pub fn from_tag(s: &str) -> Option<Self> {
        serde_json::from_str(&format!("\"{s}\"")).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::BlockType;

    const ALL: [BlockType; 18] = [
        BlockType::Heading,
        BlockType::List,
        BlockType::ListItem,
        BlockType::Blockquote,
        BlockType::Callout,
        BlockType::Table,
        BlockType::Paragraph,
        BlockType::CodeBlock,
        BlockType::MathBlock,
        BlockType::Render,
        BlockType::ThematicBreak,
        BlockType::Image,
        BlockType::Audio,
        BlockType::Video,
        BlockType::Iframe,
        BlockType::Embed,
        BlockType::File,
        BlockType::DocumentRef,
    ];

    /// 每个类型恰好落进一族。有类型两族都不进，前端按族分派渲染时就会漏掉它
    #[test]
    fn every_type_belongs_to_exactly_one_family() {
        for t in ALL {
            let families = [t.is_structural(), t.is_leaf(), t.is_reference()]
                .into_iter()
                .filter(|hit| *hit)
                .count();
            assert_eq!(families, 1, "{t:?} 必须且只能属于一族");
        }
    }

    #[test]
    fn heading_and_table_are_leaves_not_containers() {
        for t in [BlockType::Heading, BlockType::Table] {
            assert!(t.is_leaf(), "{t:?} 是叶子");
            assert!(!t.is_structural(), "{t:?} 不是容器");
        }
    }

    #[test]
    fn containers_are_the_nesting_blocks() {
        for t in [
            BlockType::List,
            BlockType::ListItem,
            BlockType::Blockquote,
            BlockType::Callout,
        ] {
            assert!(t.is_structural(), "{t:?} 是容器");
            assert!(!t.is_leaf(), "{t:?} 不是叶子");
        }
    }

    /// 展示块的正文是源码：不是文本块，全文索引和链接抽取都不收它
    #[test]
    fn a_render_block_is_a_leaf_whose_source_is_not_text() {
        assert!(BlockType::Render.is_leaf());
        assert!(!BlockType::Render.is_text());
        assert_eq!(BlockType::Render.as_str(), "render");
    }

    #[test]
    fn a_type_round_trips_through_its_name() {
        for t in ALL {
            assert_eq!(BlockType::from_tag(t.as_str()), Some(t));
        }
        assert_eq!(
            BlockType::from_tag("database_ref"),
            None,
            "占位的类型已经删掉"
        );
    }
}
