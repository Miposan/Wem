//! 存储层 — 封装 LoroTree（CRDT 同步）+ 持久化
//!
//! 领域层只依赖这里的 trait，**不直接接触 Loro API**。
//! Loro 后端实现见 [`loro_backend`]，持久化见 [`persistence`]。
//!
//! 设计：document/block 是领域主体，LoroTree 是它们的 CRDT 同步实现（附属，
//! 封装在本层内部）。

pub mod loro_backend;
pub mod persistence;
pub mod sqlite_store;

// Loro 后端：构造入口 + 快照导出/导入，对上层（daemon 同步网关）可见。
pub use loro_backend::LoroBackend;
// SQLite 主存储（知识库权威数据模型）
pub use sqlite_store::SqliteStore;

use crate::knowledge::model::{Block, BlockProperties, Document, MoveTarget};

// ─── 存储变更事件 ─────────────────────────────────────────────

/// 存储层变更事件。
///
/// `SqliteStore` 是知识库的单一真相来源，任何写入（人经 RPC、agent 经 doc_* 工具、
/// 未来 Loro 远端 update）都会发一条 [`StoreEvent`] 到内部 broadcast channel。
/// daemon 订阅后转发给所有 WS 连接（前端 `block.*`/`document.*` 广播刷新），
/// 未来 LoroSync 也订阅这里派生 CRDT update。
#[derive(Debug, Clone)]
pub enum StoreEvent {
    DocumentCreated { document: Document },
    DocumentUpdated { doc_id: String },
    DocumentDeleted { doc_id: String },
    BlockCreated { block: Block },
    BlockUpdated { doc_id: String, block_id: String },
    BlockDeleted { doc_id: String, block_id: String },
}

// ─── 文档树存储接口（文档树索引 LoroDoc 的操作）──────────────────

/// 文档树操作接口
///
/// 对应「文档树索引 LoroDoc」（常驻，存所有 document 节点的层级 + 元数据）。
pub trait DocumentStore: Send + Sync {
    fn create_document(&self, doc: &Document) -> Result<(), StoreError>;
    fn get_document(&self, doc_id: &str) -> Result<Option<Document>, StoreError>;
    fn list_children(&self, parent_doc_id: Option<&str>) -> Result<Vec<Document>, StoreError>;
    /// 所有文档（扁平，含 parent_doc_id 层级信息；前端 buildTree 组装）
    fn list_all_documents(&self) -> Result<Vec<Document>, StoreError>;
    fn rename_document(&self, doc_id: &str, title: &str) -> Result<(), StoreError>;
    fn move_document(&self, doc_id: &str, new_parent: Option<&str>) -> Result<(), StoreError>;
    fn delete_document(&self, doc_id: &str) -> Result<(), StoreError>;
    /// 文件夹式挂载文件（document 作为"挂载点"）
    fn mount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError>;
    /// 取消挂载文件
    fn unmount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError>;
}

// ─── 内容树存储接口（各 document 内容 LoroDoc 的 block 操作）──────

/// 内容树操作接口
///
/// 对应「各 document 的内容 LoroDoc」（按需加载，存该文档的 block 树）。
pub trait BlockStore: Send + Sync {
    fn create_block(&self, block: &Block) -> Result<(), StoreError>;
    fn get_block(&self, doc_id: &str, block_id: &str) -> Result<Option<Block>, StoreError>;
    /// 组合更新：type / content / properties 任选，一次 commit。
    /// 单个字段更新（高频内容保存）仍可用 update_block_content / update_block_properties。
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
    /// 设置块的列表缩进级别（平铺语义：列表嵌套靠 indent，而非物理父子）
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
