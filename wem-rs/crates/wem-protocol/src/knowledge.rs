//! 知识库协议 — 客户端展示文档树、块树所需的数据模型
//!
//! Document / Block 是产品 / API / 前端 / agent 操作的对象，是客户端↔服务端共享的
//! 领域实体（契约）。这里只放「纯领域 struct + serde」，不依赖 Loro / 存储实现。

use serde::{Deserialize, Serialize};

/// Block properties（类型相关属性的动态 map）
///
/// 不同 block_type 的属性举例：
/// - heading: { "level": 2 }
/// - code_block: { "language": "rust" }
/// - list: { "ordered": true }
/// - image: { "alt": "...", "width": 480, "caption": "..." }
/// - callout: { "emoji": "💡" }
pub type BlockProperties = serde_json::Map<String, serde_json::Value>;

/// Block 类型（三族：结构 / 叶子 / 资源引用）
///
/// block_type 是纯枚举，变体数据（heading.level / codeblock.language / list.ordered / ...）
/// 放在 Block.properties 里。类型标识与类型参数解耦的好处：
/// - 序列化简单（枚举是字符串，参数是动态 map）
/// - 转换（Turn into）容易——改 type 不动 properties
/// - 前端 / agent 处理统一
///
/// 注意：Document 不在这里——document 是文档树的通用节点（独立实体），
/// 不是 block。内容里引用别的 document 用 DocumentRef 块。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockType {
    // ─── 结构块（容器，靠子 block 表达嵌套）──────────────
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

    // ─── 叶子块（有 content 文本）──────────────────────
    /// 段落
    Paragraph,
    /// 代码块（language 在 properties；content 是代码）
    CodeBlock,
    /// 数学公式块（content 是 LaTeX）
    MathBlock,
    /// 分割线
    ThematicBreak,

    // ─── 资源引用块（有 ref_id）────────────────────────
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
            Self::Heading
                | Self::List
                | Self::ListItem
                | Self::Blockquote
                | Self::Callout
                | Self::Table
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
            Self::Image
                | Self::Audio
                | Self::Video
                | Self::Iframe
                | Self::Embed
                | Self::File
                | Self::DocumentRef
                | Self::DatabaseRef
        )
    }

    /// 序列化标识（存进 LoroMap 的 block_type 字段、传输用）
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

    /// 从序列化标识字符串解析（as_str 的逆操作）。未知标识返回 None。
    pub fn from_tag(s: &str) -> Option<Self> {
        serde_json::from_str(&format!("\"{s}\"")).ok()
    }
}

/// Block — document 内容树的一个节点
///
/// 逻辑平铺存储：块按 sort 线性顺序，无物理父子。树关系（标题区间、
/// 列表嵌套）由派生索引 block_tree_index 表达，写入时物化、可重建。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Block {
    /// 稳定 block ID（对外；与 LoroTree 的 TreeID 解耦，由 storage 层维护映射）
    pub block_id: String,

    /// 块类型（纯枚举；变体数据在 properties）
    pub block_type: BlockType,

    /// 类型相关属性
    #[serde(default)]
    pub properties: BlockProperties,

    /// 叶子文本内容（阶段1: Markdown 字符串；阶段2: 升级 LoroText 富文本）
    /// 结构块 / 资源引用块通常为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,

    /// 资源引用（资源引用块用）
    /// 取值由 block_type 决定：image/audio/video → asset_token；
    /// iframe/embed → url；file → file_id；document_ref → doc_id；database_ref → bitable_token。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,

    /// 列表缩进级别（Markdown 语义：嵌套列表用缩进表达）。
    /// 非列表块恒为 0。树关系由派生索引推导，不在此存储。
    #[serde(default)]
    pub indent: u32,

    /// 所属 document ID（内容挂载在哪篇 document）
    pub doc_id: String,

    /// 创建时间（ISO 8601）
    pub created: String,

    /// 最后修改时间（ISO 8601）
    pub modified: String,

    /// 创建者（user:{id} / agent:{id}:{name} / system）
    pub author: String,
}

impl Block {
    /// 新建一个段落 block（最常用）；时间戳由 storage 层补
    pub fn paragraph(
        block_id: impl Into<String>,
        doc_id: impl Into<String>,
        author: impl Into<String>,
    ) -> Self {
        Self {
            block_id: block_id.into(),
            block_type: BlockType::Paragraph,
            properties: BlockProperties::new(),
            content: Some(String::new()),
            ref_id: None,
            indent: 0,
            doc_id: doc_id.into(),
            created: String::new(),
            modified: String::new(),
            author: author.into(),
        }
    }
}

/// 块移动目标（平铺语义：线性排序 + 列表缩进）
///
/// 块树已平铺化，无物理父子。移动只表达线性位置（before/after），
/// 列表嵌套通过 indent 调整。
#[derive(Debug, Clone)]
pub enum MoveTarget {
    /// 排到指定块之前
    Before(String),
    /// 排到指定块之后
    After(String),
}

/// 块树派生索引视图（查询/渲染树用，非权威）
///
/// 由 storage 从 knowledge_blocks 推导物化（标题区间 + 列表缩进），
/// 任何时刻可全量重建。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockTreeIndex {
    pub block_id: String,
    /// 所属文档 ID（按文档清索引用）
    pub doc_id: String,
    /// 推导的父块 ID（标题子块 → 标题；列表子项 → 上级项；根级为 None）
    pub parent_id: Option<String>,
    /// 标题层级（1-6）或列表嵌套深度
    pub level: u32,
    /// 人类路径，如 /A/A.1
    pub hpath: String,
}

/// Document — 文档树节点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    /// 稳定 document ID，同时是它的内容 LoroDoc 的存储 key。
    pub doc_id: String,

    /// 标题
    pub title: String,

    /// 图标（emoji / 自定义 path）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,

    /// 文件夹式挂载文件列表（file_id 引用资源系统）
    ///
    /// document 作为"文件夹/挂载点"时挂的文件；和子 document 一起构成
    /// document 的"文件夹子项"。正文流里插文件则用 file block（另一种机制）。
    #[serde(default)]
    pub file_ids: Vec<String>,

    /// 标签（分类/检索用）
    #[serde(default)]
    pub tags: Vec<String>,

    /// 父 document ID（文档树层级；workspace 根为 None）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_doc_id: Option<String>,

    /// 创建时间（epoch 毫秒字符串，可字符串排序）
    pub created: String,

    /// 最后修改时间（epoch 毫秒字符串）
    pub modified: String,

    /// 创建者（user:{id} / agent:{id}:{name} / system）
    pub author: String,

    /// 权限预留（当前 None = 无限制；未来 daemon 仲裁 r/w/删）。schema 占位，不实做逻辑。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
}

impl Document {
    /// 新建一个 document（storage 层负责补时间戳/id）
    pub fn new(
        doc_id: impl Into<String>,
        title: impl Into<String>,
        author: impl Into<String>,
    ) -> Self {
        Self {
            doc_id: doc_id.into(),
            title: title.into(),
            icon: None,
            file_ids: Vec::new(),
            tags: Vec::new(),
            parent_doc_id: None,
            created: String::new(),
            modified: String::new(),
            author: author.into(),
            permission: None,
        }
    }
}
