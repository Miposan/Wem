//! 存储层 — 封装 LoroTree（CRDT 同步）+ 持久化 + 派生投影
//!
//! 领域层（service）只依赖这里的 trait，**不直接接触 Loro API**。
//! Loro 后端实现见 [`loro_backend`]，持久化见 [`persistence`]，派生投影见 [`index`]。
//!
//! 设计：document/block 是领域主体，LoroTree 是它们的 CRDT 同步实现（附属，
//! 封装在本层内部）。参见记忆 `loro_knowledge_spike` 的「LoroTree 是附属」。

pub mod index;
pub mod loro_backend;
pub mod persistence;

// Loro 后端：构造入口 + 快照导出，对上层（service / daemon）可见。
pub use loro_backend::LoroBackend;

use crate::knowledge::model::{Block, BlockProperties, Document};

// ─── 文档树存储接口（文档树索引 LoroDoc 的操作）──────────────────

/// 文档树操作接口
///
/// 对应「文档树索引 LoroDoc」（常驻，存所有 document 节点的层级 + 元数据）。
pub trait DocumentStore: Send + Sync {
    /// 创建 document（含挂载到父 document）
    fn create_document(&self, doc: &Document) -> Result<(), StoreError>;
    /// 取单个 document（含元数据 + parent）
    fn get_document(&self, doc_id: &str) -> Result<Option<Document>, StoreError>;
    /// 列出某 parent 下的子 document（parent=None 列 workspace 根级）
    fn list_children(&self, parent_doc_id: Option<&str>) -> Result<Vec<Document>, StoreError>;
    /// 重命名
    fn rename_document(&self, doc_id: &str, title: &str) -> Result<(), StoreError>;
    /// 移动到新 parent（文档树重组；CRDT 安全）
    fn move_document(&self, doc_id: &str, new_parent: Option<&str>) -> Result<(), StoreError>;
    /// 软删（LoroTree delete）
    fn delete_document(&self, doc_id: &str) -> Result<(), StoreError>;
    /// 文件夹式挂载文件
    fn mount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError>;
    /// 取消挂载文件
    fn unmount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError>;
}

// ─── 内容树存储接口（各 document 内容 LoroDoc 的 block 操作）──────

/// 内容树操作接口
///
/// 对应「各 document 的内容 LoroDoc」（按需加载，存该文档的 block 树）。
/// 所有操作以 `doc_id` 定位文档。
pub trait BlockStore: Send + Sync {
    /// 创建 block（挂到 parent_block 下）
    fn create_block(&self, block: &Block) -> Result<(), StoreError>;
    /// 取单个 block
    fn get_block(&self, doc_id: &str, block_id: &str) -> Result<Option<Block>, StoreError>;
    /// 更新叶子文本（阶段1: Markdown 字符串）
    fn update_block_content(&self, doc_id: &str, block_id: &str, content: &str) -> Result<(), StoreError>;
    /// 更新 properties
    fn update_block_properties(
        &self,
        doc_id: &str,
        block_id: &str,
        props: &BlockProperties,
    ) -> Result<(), StoreError>;
    /// 移动 block（内容树内重排/改嵌套；CRDT 安全）
    fn move_block(&self, doc_id: &str, block_id: &str, new_parent: Option<&str>) -> Result<(), StoreError>;
    /// 软删
    fn delete_block(&self, doc_id: &str, block_id: &str) -> Result<(), StoreError>;
    /// 列出文档全部 block（扁平，含 parent_block_id 供前端组装树）
    fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, StoreError>;
}

// ─── 错误 ──────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("document not found: {0}")]
    DocumentNotFound(String),
    #[error("block not found: {0}")]
    BlockNotFound(String),
    #[error("parent not found: {0}")]
    ParentNotFound(String),
    #[error("loro error: {0}")]
    Loro(String),
    #[error("db error: {0}")]
    Db(String),
}
