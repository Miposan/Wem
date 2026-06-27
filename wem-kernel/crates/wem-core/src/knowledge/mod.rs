//! Knowledge — 知识管理基底（受管控、高度定制的文件系统）
//!
//! Wem 的内置知识存储：document 是通用节点（文件夹 + 文档 + 文件挂载点），
//! block 是文档内容单元。多端同步/历史由 Loro CRDT 承担。
//!
//! 领域分层（document/block 是主体，LoroTree 是附属实现）：
//! - `model`    — 领域实体（[`Document`] / [`Block`] / [`BlockType`]）—— 主体，不依赖 Loro
//! - `storage`  — 存储层（封装 LoroTree CRDT + 持久化）—— 附属，Loro 被关在本层
//! - `markdown` — block ↔ Markdown 序列化（导入/导出、未来 agent 注入层的基础）
//!
//! 注：老架构的 service 层（DocumentService/BlockService，REST CRUD 包装）已删除。
//! 新架构下 knowledge 通过 **Loro 同步网关** 暴露（前端持有 LoroDoc 副本，WS 收发
//! update），daemon 不再走 REST CRUD。设计见 `Note/block_system_Loro方案-2026-06-26.md`。

pub mod markdown;
pub mod model;
pub mod storage;

pub use model::{Block, BlockProperties, BlockType, Document};
pub use storage::{BlockStore, DocumentStore, LoroBackend, StoreError};
