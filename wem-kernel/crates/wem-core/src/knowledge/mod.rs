//! Knowledge — 知识管理基底
//!
//! Wem 的内置知识存储：document 是通用节点，block 是文档内容单元。
//!
//! 领域分层：
//! - `model`   — 领域实体（Document / Block / BlockType），不依赖存储实现
//! - `storage` — SQLite 主存储（权威数据源）。Loro 多端同步为可选插件（feature = "loro"）
//!
//! agent 通过 doc_* 工具读写知识库（见 agent/tools/knowledge_ops.rs）。

pub mod model;
pub mod storage;

pub use model::{Block, BlockProperties, BlockType, Document};
pub use storage::{BlockStore, DocumentStore, StoreError};
