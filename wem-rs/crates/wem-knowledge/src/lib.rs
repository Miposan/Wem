//! Knowledge — 知识库
//!
//! Wem 的内置知识存储：document 是通用节点，block 是文档内容单元。
//!
//! - schema — 知识库自己的表结构，连接与 PRAGMA 在 wem-db
//! - storage — SQLite 主存储（权威数据源）。Loro 多端同步为可选插件（feature = "loro"）
//!
//! 领域实体（Document / Block / BlockType）定义在 wem-protocol::knowledge
//! （客户端↔服务端共享），使用方直接从那里 import。
//! 读写方：daemon 的 ws knowledge RPC（前端编辑器直连，不经 agent 工具）。

#![warn(unreachable_pub)]

mod schema;
pub mod storage;

pub use storage::{BlockStore, DocumentStore, StoreError};
