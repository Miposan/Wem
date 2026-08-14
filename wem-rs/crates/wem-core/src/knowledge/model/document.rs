//! Document 领域实体
//!
//! Document 是知识库文档树的节点：标题 + 图标 + 层级（parent_doc_id）+ 时间戳/作者。
//! 自身的内容（正文）由内容 LoroDoc 的 block 树承载（见 [`super::storage`])。
//!
//! 这是**领域层视图对象**——由 storage 层从文档树索引 LoroDoc 组装，不依赖 Loro。

/// Document — 文档树节点
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Document {
    /// 稳定 document ID，同时是它的内容 LoroDoc 的存储 key。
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

    /// 创建时间（epoch 毫秒字符串，可字符串排序）
    pub created: String,

    /// 最后修改时间（epoch 毫秒字符串）
    pub modified: String,

    /// 创建者（`user:{id}` / `agent:{id}:{name}` / `system`）
    pub author: String,

    /// 权限预留（当前 `None` = 无限制；未来 daemon 仲裁 r/w/删）。schema 占位，不实做逻辑。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
}

impl Document {
    /// 新建一个 document（storage 层负责补时间戳/id）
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
            permission: None,
        }
    }
}
