//! 响应体 DTO — 新 knowledge API
//!
//! 多数响应直接用 model 类型（[`Document`] / [`Block`] 已实现 Serialize），
//! 仅在需要语义包装时定义专用类型。这些类型同时被 HTTP handler
//! （包成 `ApiResponse<T>`）与 WebSocket JSON-RPC（直接作为 `result`）消费，
//! 故注释只描述语义，不绑定传输。

use serde::Serialize;

use crate::knowledge::model::{Block, Document};

/// 文档内容：元信息 + 扁平 block 列表。
///
/// 前端按 `parent_block_id` 自行组装渲染树（后端不做树形包装，
/// 避免 CRDT 扁平存储与树形响应之间的双向转换损耗）。
#[derive(Debug, Serialize)]
pub struct DocumentContentResult {
    pub document: Document,
    pub blocks: Vec<Block>,
}

/// 面包屑（祖先链）：根在前，当前文档在末尾。
#[derive(Debug, Serialize)]
pub struct BreadcrumbResult {
    pub items: Vec<Document>,
}
