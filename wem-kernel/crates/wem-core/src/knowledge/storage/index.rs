//! 派生投影 — documents / blocks / blocks_fts（从 LoroDoc 投影）
//!
//! 阶段 1 占位：完整实现（subscribe LoroDoc 事件 → 增量更新派生表 + 全量重建）待补。
//!
//! 目标设计：
//! - `documents` 表 ← 从文档树索引 Doc 投影（文档检索）
//! - `blocks` 表 ← 从各内容 Doc 投影（block 结构化检索）
//! - `blocks_fts`（FTS5）← 从各内容 Doc 提取 content_text（全文搜索）
//! - 派生表是非权威索引，可重建、最终一致。

#![allow(dead_code)]

use super::StoreError;

/// 投影占位：阶段 1 后续补完整实现
pub fn rebuild_all() -> Result<(), StoreError> {
    // TODO: 遍历 LoroDoc 重灌派生表
    Ok(())
}
