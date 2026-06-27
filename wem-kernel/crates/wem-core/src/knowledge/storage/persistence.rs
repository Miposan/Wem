//! 持久化 — LoroDoc snapshot 落盘（文件系统）
//!
//! 设计：每个 LoroDoc 一个 `.loro` 快照文件（CRDT 自包含二进制）。
//! - 文档树索引 → `<data_root>/knowledge/index.loro`
//! - 各文档内容 → `<data_root>/knowledge/content/<doc_id>.loro`
//!
//! 冷启动：[`load_index`] / [`load_content`] 读快照 import 到 LoroDoc（文件不存在
//! 视为空新建）；content 按需加载（首次访问该文档时）。
//! 持久化：[`save_index`] / [`save_content`] 导出快照覆盖写。
//!
//! 未来多端实时同步走 Loro subscribe（WS 推送 update），快照仅用于冷启动 +
//! 离线兜底；届时可叠加 append-only update 文件做增量，快照定期 compaction。

use std::path::{Path, PathBuf};

use loro::{ExportMode, LoroDoc};

use super::StoreError;

/// knowledge 数据根目录
pub fn bs_dir(data_root: &Path) -> PathBuf {
    data_root.join("knowledge")
}

fn index_path(data_root: &Path) -> PathBuf {
    bs_dir(data_root).join("index.loro")
}

fn content_dir(data_root: &Path) -> PathBuf {
    bs_dir(data_root).join("content")
}

fn content_path(data_root: &Path, doc_id: &str) -> PathBuf {
    content_dir(data_root).join(format!("{doc_id}.loro"))
}

/// 导出 LoroDoc 快照字节
fn export_snapshot(doc: &LoroDoc) -> Result<Vec<u8>, StoreError> {
    doc.export(ExportMode::Snapshot).map_err(|e| StoreError::Loro(format!("{e:?}")))
}

/// 把 LoroDoc 快照写入文件（覆盖；自动建父目录）
fn write_snapshot(path: &Path, doc: &LoroDoc) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| StoreError::Db(e.to_string()))?;
    }
    let bytes = export_snapshot(doc)?;
    std::fs::write(path, bytes).map_err(|e| StoreError::Db(e.to_string()))
}

/// 从文件读快照并 import 到 LoroDoc。文件不存在返回 `Ok(false)`（视为空文档）。
fn read_snapshot(path: &Path, doc: &LoroDoc) -> Result<bool, StoreError> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(StoreError::Db(e.to_string())),
    };
    doc.import(&bytes).map_err(|e| StoreError::Loro(format!("{e:?}")))?;
    Ok(true)
}

// ─── 对外 API ───────────────────────────────────────────────

pub fn save_index(data_root: &Path, doc: &LoroDoc) -> Result<(), StoreError> {
    write_snapshot(&index_path(data_root), doc)
}

pub fn load_index(data_root: &Path, doc: &LoroDoc) -> Result<bool, StoreError> {
    read_snapshot(&index_path(data_root), doc)
}

pub fn save_content(data_root: &Path, doc_id: &str, doc: &LoroDoc) -> Result<(), StoreError> {
    write_snapshot(&content_path(data_root, doc_id), doc)
}

pub fn load_content(data_root: &Path, doc_id: &str, doc: &LoroDoc) -> Result<bool, StoreError> {
    read_snapshot(&content_path(data_root, doc_id), doc)
}
