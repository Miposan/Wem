//! Knowledge — 知识管理基底
//!
//! Wem 的内置知识存储：document 是通用节点，block 是文档内容单元。
//!
//! - `storage` — SQLite 主存储（权威数据源）。Loro 多端同步为可选插件（feature = "loro"）
//!
//! 领域实体（Document / Block / BlockType）定义在 wem-protocol::knowledge
//! （客户端↔服务端共享），使用方直接从那里 import。
//! agent 通过 doc_* 工具读写知识库（见 agent/tools/knowledge_ops.rs）。

pub mod storage;

pub use storage::{BlockStore, DocumentStore, StoreError};
