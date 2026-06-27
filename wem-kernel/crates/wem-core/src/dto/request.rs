//! 请求体 DTO — 新 knowledge API（CRDT-backed，精简契约）
//!
//! 设计原则：只暴露 [`crate::knowledge::service`] 已支持的基础 CRUD。
//! 旧架构的 split / merge / restore / batch / export / import / undo / redo 等
//! 编辑器级或 oplog 概念操作，**不再作为后端 API** —— 前端直接操作 CRDT 或走
//! Loro time-travel，后端只承担持久化 + 派生索引 + 多端同步。
//!
//! 这些类型仅用于 HTTP / WS 反序列化，不涉及存储内部结构。

use serde::Deserialize;

use crate::knowledge::model::{BlockProperties, BlockType};

// ─── Block CRUD（doc_id 定位文档内容树）──────────────────────────

/// 创建 Block。叶子块可选附带初始 content；结构块忽略 content。
#[derive(Debug, Deserialize)]
pub struct CreateBlockReq {
    pub doc_id: String,
    pub block_type: BlockType,
    /// 父块 ID（None = 文档根）
    #[serde(default)]
    pub parent_id: Option<String>,
    /// 叶子块初始文本
    #[serde(default)]
    pub content: Option<String>,
}

/// 更新 Block —— content 与 properties 至少传其一。
#[derive(Debug, Deserialize)]
pub struct UpdateBlockReq {
    pub doc_id: String,
    pub id: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub properties: Option<BlockProperties>,
}

/// 移动 Block（同文档内重排 / 改嵌套）。
#[derive(Debug, Deserialize)]
pub struct MoveBlockReq {
    pub doc_id: String,
    pub id: String,
    /// 目标父块（None = 文档根）
    #[serde(default)]
    pub target_parent_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeleteBlockReq {
    pub doc_id: String,
    pub id: String,
}

#[derive(Debug, Deserialize)]
pub struct GetBlockReq {
    pub doc_id: String,
    pub id: String,
}

#[derive(Debug, Deserialize)]
pub struct ListBlocksReq {
    pub doc_id: String,
}

// ─── Document CRUD（文档树索引）────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct CreateDocumentReq {
    pub title: String,
    /// 父文档（None = workspace 根）
    #[serde(default)]
    pub parent_id: Option<String>,
    /// emoji 图标
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RenameDocumentReq {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Deserialize)]
pub struct MoveDocumentReq {
    pub id: String,
    /// 目标父文档（None = workspace 根）
    #[serde(default)]
    pub target_parent_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeleteDocumentReq {
    pub id: String,
}

#[derive(Debug, Deserialize)]
pub struct GetDocumentReq {
    pub id: String,
}

/// 列子文档：parent_id=None 列 workspace 根级。
#[derive(Debug, Deserialize, Default)]
pub struct ListChildrenReq {
    #[serde(default)]
    pub parent_id: Option<String>,
}
