//! Block System — 知识管理基底（受管控、高度定制的文件系统）
//!
//! Wem 的内置文件系统：document 是通用节点（文件夹 + 文档 + 文件挂载点），
//! block 是文档内容单元。多端同步/历史由 Loro CRDT 承担。
//!
//! 领域分层（document/block 是主体，LoroTree 是附属实现）：
//! - `model`   — 领域实体（[`Document`] / [`Block`] / [`BlockType`]）—— 主体，不依赖 Loro
//! - `storage` — 存储层（封装 LoroTree CRDT + 持久化 + 派生投影）—— 附属，Loro 被关在本层
//! - `service` — 领域服务（[`DocumentService`] / [`BlockService`]，调 storage trait）
//!
//! 设计依据：方案文档 `Note/knowledge_Loro方案-2026-06-26.md` + 记忆 `loro_knowledge_spike`。

pub mod markdown;
pub mod model;
pub mod service;
pub mod storage;

// 领域主体（对外）
pub use model::{Block, BlockProperties, BlockType, Document};
// 领域服务
pub use service::{BlockService, DocumentService};
// 存储（Loro 后端 + trait）
pub use storage::loro_backend::LoroBackend;
pub use storage::{BlockStore, DocumentStore, StoreError};
