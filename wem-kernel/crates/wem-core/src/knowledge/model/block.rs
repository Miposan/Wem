//! Block 领域实体
//!
//! Block 是 document **内容树**的结构化单元（段落/标题/列表/代码块/...）。
//!
//! 这是**领域层视图对象**——由 storage 层从 LoroTree 组装出来，供领域层
//! （service）、前端、agent 操作。**不依赖 Loro**（Loro 被封装在 storage 内部）。
//!
//! 对应 LoroTree 节点的关联 Map 字段（见方案文档 P0-2 schema）：
//! - `block_id` / `block_type` / `properties` / `content` / `ref_id` / 时间戳 / author
//!   → 存在节点关联 Map
//! - `parent_block_id` / 兄弟排序 / 软删 / 版本 → LoroTree 管（领域层读出来填充）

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

    /// 父 block ID（内容树层级；文档内容树的根 block 为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_block_id: Option<String>,

    /// 所属 document ID（内容树挂载在哪篇 document）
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
            parent_block_id: None,
            doc_id: doc_id.into(),
            created: String::new(),
            modified: String::new(),
            author: author.into(),
        }
    }
}

/// 块移动目标（覆盖三种语义：reparent / 排到某兄弟之前 / 排到某兄弟之后）
///
/// - [`MoveTarget::Child`]：把块挂到 `parent` 下（append 到末尾）。`None` = 提升到文档根。
/// - [`MoveTarget::Before`] / [`MoveTarget::After`]：排到指定兄弟块的前/后
///   （Loro `mov_before` / `mov_after`，自动跨父重排）。
///
/// 拖拽 before/after、列表缩进/反缩进、heading 嵌套都通过这三者表达。
#[derive(Debug, Clone)]
pub enum MoveTarget {
    /// 挂到 parent 下（append）；None = 文档根
    Child(Option<String>),
    /// 排到指定兄弟块之前
    Before(String),
    /// 排到指定兄弟块之后
    After(String),
}
