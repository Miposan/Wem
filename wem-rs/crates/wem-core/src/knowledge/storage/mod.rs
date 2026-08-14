//! 存储层 — SQLite 主存储 + 可选 Loro CRDT 同步
//!
//! `SqliteStore` 是知识库的**单一真相来源**，直接实现 DocumentStore + BlockStore trait。
//! Loro 多端同步（feature = "loro"）是可选插件，从 SQLite 的事件流派生 CRDT 状态。

pub mod sqlite_store;

#[cfg(feature = "loro")]
pub mod loro_backend;
#[cfg(feature = "loro")]
pub mod persistence;

#[cfg(feature = "loro")]
pub use loro_backend::LoroBackend;

// SQLite 主存储（知识库权威数据模型）
pub use sqlite_store::SqliteStore;

use crate::knowledge::model::{Block, BlockProperties, Document, MoveTarget};

// ─── 文档树存储接口 ───────────────────────────────────────────

pub trait DocumentStore: Send + Sync {
    fn create_document(&self, doc: &Document) -> Result<(), StoreError>;
    fn get_document(&self, doc_id: &str) -> Result<Option<Document>, StoreError>;
    fn list_children(&self, parent_doc_id: Option<&str>) -> Result<Vec<Document>, StoreError>;
    fn list_all_documents(&self) -> Result<Vec<Document>, StoreError>;
    fn rename_document(&self, doc_id: &str, title: &str) -> Result<(), StoreError>;
    fn move_document(&self, doc_id: &str, new_parent: Option<&str>) -> Result<(), StoreError>;
    fn delete_document(&self, doc_id: &str) -> Result<(), StoreError>;
    fn mount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError>;
    fn unmount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError>;
}

// ─── 内容树存储接口 ───────────────────────────────────────────

pub trait BlockStore: Send + Sync {
    fn create_block(&self, block: &Block) -> Result<(), StoreError>;
    fn get_block(&self, doc_id: &str, block_id: &str) -> Result<Option<Block>, StoreError>;
    fn update_block(
        &self,
        doc_id: &str,
        block_id: &str,
        block_type: Option<crate::knowledge::model::BlockType>,
        content: Option<&str>,
        properties: Option<&BlockProperties>,
    ) -> Result<(), StoreError>;
    fn update_block_type(
        &self,
        doc_id: &str,
        block_id: &str,
        block_type: crate::knowledge::model::BlockType,
    ) -> Result<(), StoreError>;
    fn update_block_content(&self, doc_id: &str, block_id: &str, content: &str) -> Result<(), StoreError>;
    fn update_block_properties(
        &self,
        doc_id: &str,
        block_id: &str,
        props: &BlockProperties,
    ) -> Result<(), StoreError>;
    fn move_block(&self, doc_id: &str, block_id: &str, target: MoveTarget) -> Result<(), StoreError>;
    fn set_block_indent(&self, doc_id: &str, block_id: &str, indent: u32) -> Result<(), StoreError>;
    fn delete_block(&self, doc_id: &str, block_id: &str) -> Result<(), StoreError>;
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

// ─── 存储变更事件（供 daemon 广播给前端）──────────────────────

#[derive(Debug, Clone)]
pub enum StoreEvent {
    DocumentCreated { document: Document },
    DocumentUpdated { doc_id: String },
    DocumentDeleted { doc_id: String },
    BlockCreated { block: Block },
    BlockUpdated { doc_id: String, block_id: String },
    BlockDeleted { doc_id: String, block_id: String },
}
