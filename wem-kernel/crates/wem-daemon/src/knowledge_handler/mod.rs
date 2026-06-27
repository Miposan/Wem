//! HTTP 处理层（knowledge）
//!
//! Axum route handlers，解析 HTTP 请求 → 调用 service 层 → 返回响应。
//! 基于 CRDT 新方案，API 面精简为基础 CRUD：
//! - `document` — `/api/v1/documents/*`  文档树 CRUD + 面包屑
//! - `block`    — `/api/v1/blocks/*`     内容块 CRUD
//! - `asset`    — `/api/v1/assets/*`     资源文件上传 / 静态服务
//!
//! 旧架构的 oplog / SSE event / tags / search / split / merge / batch / restore
//! 已移除：undo/history 走 Loro time-travel（前端）、实时同步走 Loro subscribe
//! （未来）、split/merge 是编辑器操作（前端）、search 待派生 FTS 模块。

pub mod asset;
pub mod block;
pub mod document;
pub mod event;

use std::sync::Arc;

use wem_core::knowledge::service::{BlockService, DocumentService};

/// knowledge 路由共享状态：文档树服务 + 内容块服务（二者共享同一 LoroBackend）。
#[derive(Clone)]
pub struct KnowledgeState {
    pub doc: Arc<DocumentService>,
    pub block: Arc<BlockService>,
}

pub use block::{create_block, delete_block, get_block, list_blocks, move_block, update_block};
pub use document::{
    create_document, delete_document, get_breadcrumb, get_document, list_documents, move_document,
    rename_document,
};
pub use event::health;
