//! 存储层 — SQLite 主存储 + 可选 Loro CRDT 同步
//!
//! `SqliteStore`（[`sqlite`] 目录，一概念一文件）是知识库的**单一真相来源**，
//! 直接实现 [`DocumentStore`] + [`BlockStore`] 契约（类型在 [`types`]）。
//! Loro 多端同步（feature = "loro"）是可选插件，从 SQLite 的事件流派生 CRDT 状态。

pub mod sqlite;
pub mod types;

#[cfg(feature = "loro")]
pub mod loro_backend;
#[cfg(feature = "loro")]
pub mod persistence;

#[cfg(feature = "loro")]
pub use loro_backend::LoroBackend;

pub use sqlite::SqliteStore;
pub use types::{BlockStore, DocumentStore, StoreError, StoreEvent};
