//! Block 领域实体
//!
//! Block 是 document **内容**的结构化单元（段落/标题/列表/代码块/...）。
//!
//! **逻辑平铺存储**：块按 `sort` 线性顺序，无物理父子。树关系（标题区间、
//! 列表嵌套）由派生索引 `block_tree_index` 表达（见 `BlockTreeIndex`），
//! 写入时物化、可重建。块类型 = Markdown 语法结构；语义标注放 `properties`。

use super::BlockType;

/// Block properties（类型相关属性的动态 map）
///
/// 不同 `block_type` 的属性举例：
/// - `heading`: `{ "level": 2 }`
/// - `code_block`: `{ "language": "rust" }`
/// - `list`: `{ "ordered": true }`
/// - `image`: `{ "alt": "...", "width": 480, "caption": "..." }`
/// - `callout`: `{ "emoji": "💡" }`
pub type BlockProperties = serde_json::Map<String, serde_json::Value>;

/// Block — document 内容树的一个节点
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Block {
    /// 稳定 block ID（对外；与 LoroTree 的 TreeID 解耦，由 storage 层维护映射）
    pub block_id: String,

    /// 块类型（纯枚举；变体数据在 `properties`）
    pub block_type: BlockType,

    /// 类型相关属性
    #[serde(default)]
    pub properties: BlockProperties,

    /// 叶子文本内容（阶段1: Markdown 字符串；阶段2: 升级 LoroText 富文本）
    /// 结构块 / 资源引用块通常为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,

    /// 资源引用（资源引用块用）
    /// 取值由 `block_type` 决定：image/audio/video → asset_token；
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

    /// 创建者（`user:{id}` / `agent:{id}:{name}` / `system`）
    pub author: String,
}

impl Block {
    /// 新建一个段落 block（最常用）；时间戳由 storage 层补
    pub fn paragraph(block_id: impl Into<String>, doc_id: impl Into<String>, author: impl Into<String>) -> Self {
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
/// 块树已平铺化，无物理父子。移动只表达**线性位置**（before/after），
/// 列表嵌套通过 `indent` 调整。
#[derive(Debug, Clone)]
pub enum MoveTarget {
    /// 排到指定块之前
    Before(String),
    /// 排到指定块之后
    After(String),
}

/// 块树派生索引视图（查询/渲染树用，非权威）
///
/// 由 storage 从 `knowledge_blocks` 推导物化（标题区间 + 列表缩进），
/// 任何时刻可全量重建。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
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
