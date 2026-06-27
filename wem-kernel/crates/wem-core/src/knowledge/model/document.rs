//! Document 领域实体
//!
//! Document 是 Wem 文件系统的**通用节点**——兼具三重身份：
//! - **文件夹**：挂子 document（文档树嵌套）
//! - **文档**：有自己的内容树（block 树，在外挂的内容 LoroDoc 里）
//! - **挂载点**：挂载任意文件（pdf/py/md/...，引用资源系统）
//!
//! 这是**领域层视图对象**——由 storage 层从文档树索引 LoroDoc 组装。
//! 不依赖 Loro。
//!
//! 对应文档树索引 LoroDoc 的 document 节点关联 Map 字段（P0-2 schema）。

/// Document — 文件系统通用节点
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Document {
    /// 稳定 document ID
    ///
    /// 同时是它的**内容 LoroDoc 的存储 key**（统一寻址，不需单独 ref 字段）。
    pub doc_id: String,

    /// 标题
    pub title: String,

    /// 图标（emoji / 自定义 path）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,

    /// 文件夹式挂载文件列表（`file_id` 引用资源系统）
    ///
    /// document 作为"文件夹/挂载点"时挂的文件；和子 document 一起构成
    /// document 的"文件夹子项"。正文流里插文件则用 `file` block（另一种机制）。
    #[serde(default)]
    pub file_ids: Vec<String>,

    /// 标签（分类/检索用）
    #[serde(default)]
    pub tags: Vec<String>,

    /// 父 document ID（文档树层级；workspace 根为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_doc_id: Option<String>,

    /// 创建时间（ISO 8601）
    pub created: String,

    /// 最后修改时间（ISO 8601）
    pub modified: String,

    /// 创建者（`user:{id}` / `agent:{id}:{name}` / `system`）
    pub author: String,
}

impl Document {
    /// 新建一个 document（简化构造；storage 层负责补时间戳/id）
    pub fn new(doc_id: impl Into<String>, title: impl Into<String>, author: impl Into<String>) -> Self {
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
        }
    }
}
