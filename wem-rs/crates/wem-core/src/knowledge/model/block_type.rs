//! Block 类型枚举
//!
//! block_type 是**纯枚举**（三族），变体数据（heading.level / codeblock.language /
//! list.ordered / ...）放在 `Block.properties` 里。
//!
//! 这是 P0-2 的决策：类型标识与类型参数解耦。好处：
//! - 序列化简单（枚举是字符串，参数是动态 map）
//! - 转换（Turn into）容易——改 type 不动 properties
//! - LoroMap 承载自然（block_type 是 string 字段，properties 是嵌套 Map）
//! - 前端/agent 处理统一

/// Block 类型（三族：结构 / 叶子 / 资源引用）
///
/// 注意：`Document` 不在这里——document 是文件系统的通用节点（独立实体），
/// 不是 block。内容里引用别的 document 用 `DocumentRef` 块。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockType {
    // ─── 结构块（容器，靠子 block 表达嵌套）──────────────────────
    /// 标题（level 在 properties）
    Heading,
    /// 列表（ordered 在 properties）
    List,
    /// 列表项
    ListItem,
    /// 引用块
    Blockquote,
    /// 提示块（emoji 在 properties）
    Callout,
    /// 表格
    Table,

    // ─── 叶子块（有 content 文本）──────────────────────────────
    /// 段落
    Paragraph,
    /// 代码块（language 在 properties；content 是代码）
    CodeBlock,
    /// 数学公式块（content 是 LaTeX）
    MathBlock,
    /// 分割线
    ThematicBreak,

    // ─── 资源引用块（有 ref_id）────────────────────────────────
    /// 图片（ref_id = asset_token）
    Image,
    /// 音频（ref_id = asset_token）
    Audio,
    /// 视频（ref_id = asset_token）
    Video,
    /// 内嵌网页（ref_id = url）
    Iframe,
    /// 嵌入（ref_id = url）
    Embed,
    /// 通用文件（ref_id = file_id；正文流插文件）
    File,
    /// document 引用（ref_id = doc_id）
    DocumentRef,
    /// 数据库引用（ref_id = bitable_token；阶段占位）
    DatabaseRef,
}

impl BlockType {
    /// 是否结构块（有子 block，靠嵌套表达结构）
    pub fn is_structural(self) -> bool {
        matches!(
            self,
            Self::Heading | Self::List | Self::ListItem | Self::Blockquote | Self::Callout | Self::Table
        )
    }

    /// 是否叶子块（有 content 文本）
    pub fn is_leaf(self) -> bool {
        matches!(
            self,
            Self::Paragraph | Self::CodeBlock | Self::MathBlock | Self::ThematicBreak
        )
    }

    /// 是否资源引用块（有 ref_id 指向外部资源）
    pub fn is_resource_ref(self) -> bool {
        matches!(
            self,
            Self::Image | Self::Audio | Self::Video | Self::Iframe | Self::Embed
                | Self::File | Self::DocumentRef | Self::DatabaseRef
        )
    }

    /// 序列化标识（存进 LoroMap 的 `block_type` 字段、传输用）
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
            Self::ThematicBreak => "thematic_break",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Iframe => "iframe",
            Self::Embed => "embed",
            Self::File => "file",
            Self::DocumentRef => "document_ref",
            Self::DatabaseRef => "database_ref",
        }
    }
}
