//! 持久化 — LoroDoc snapshot 落盘（文件系统）
//!
//! 设计：每个 LoroDoc 一个 .loro 快照文件（CRDT 自包含二进制）。
//! - 文档树索引 → <data_root>/knowledge/index.loro
//! - 各文档内容 → <data_root>/knowledge/content/<doc_id>.loro
//!
//! 冷启动：load_index / load_content 读快照 import 到 LoroDoc（文件不存在
//! 视为空新建）；内容按需加载（首次访问该文档时）。
//! 持久化：save_index_bytes / save_content_bytes 接收已 export 的字节
//! 写盘——export 在 super::loro_backend::LoroBackend::persist_all 的锁内完成，
//! 写盘在锁外，避免慢 IO 阻塞读路径。
//!
//! 未来多端实时同步走 Loro subscribe（WS 推送 update），快照仅用于冷启动 +
//! 离线兜底；届时可叠加 append-only update 文件做增量，快照定期 compaction。

use std::path::{Path, PathBuf};

use loro::LoroDoc;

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
    // 防 path traversal：doc_id 只允许 [a-zA-Z0-9-]（UUID 格式或 "index"）
    debug_assert!(
        !doc_id.is_empty()
            && doc_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-'),
        "invalid doc_id for content_path: {doc_id}"
    );
    content_dir(data_root).join(format!("{doc_id}.loro"))
}

/// 把字节写入文件（覆盖；自动建父目录）
fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| StoreError::Db(e.to_string()))?;
    }
    std::fs::write(path, bytes).map_err(|e| StoreError::Db(e.to_string()))
}

/// 从文件读快照并 import 到 LoroDoc。文件不存在返回 Ok(false)（视为空文档）。
fn read_snapshot(path: &Path, doc: &LoroDoc) -> Result<bool, StoreError> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(StoreError::Db(e.to_string())),
    };
    doc.import(&bytes)
        .map_err(|e| StoreError::Loro(format!("{e:?}")))?;
    Ok(true)
}

// ─── 对外 API ───────────────────────────────────────────────

/// 写入文档树索引快照（字节由调用方 export）。
pub fn save_index_bytes(data_root: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    write_bytes(&index_path(data_root), bytes)
}

/// 写入某文档内容快照（字节由调用方 export）。
pub fn save_content_bytes(data_root: &Path, doc_id: &str, bytes: &[u8]) -> Result<(), StoreError> {
    write_bytes(&content_path(data_root, doc_id), bytes)
}

/// 冷启动：加载文档树索引快照到 LoroDoc。文件不存在返回 Ok(false)。
pub fn load_index(data_root: &Path, doc: &LoroDoc) -> Result<bool, StoreError> {
    read_snapshot(&index_path(data_root), doc)
}

/// 按需加载某文档内容快照到 LoroDoc。文件不存在返回 Ok(false)。
pub fn load_content(data_root: &Path, doc_id: &str, doc: &LoroDoc) -> Result<bool, StoreError> {
    read_snapshot(&content_path(data_root, doc_id), doc)
}
