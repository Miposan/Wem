//! 资源文件存储 —— 纯文件 IO（sha256 去重 + 分目录），不依赖 knowledge 树。
//!
//! 定位：document 通过 [`wem_core::knowledge::storage::DocumentStore::mount_file`]
//! 把 `file_id` 逻辑挂载到文档；本模块只负责字节落盘与寻址，二者解耦。
//! 放在 daemon 而非 core，因为只有 HTTP 端需要磁盘资源服务（CLI / TUI 不上传文件）。

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// 上传结果
pub struct UploadResult {
    pub original_name: String,
    /// 相对存储路径（前端凭此 `GET /api/v1/assets/<path>` 取回）
    pub path: String,
}

/// 写入文件（按 sha256 内容去重）。
///
/// 存储布局：`<data_root>/assets/<hash[0..2]>/<hash><ext>`（二级目录避免单目录膨胀）。
/// 相同内容命中已存在文件则跳过写入。
pub fn upload_file(data_root: &str, original_name: &str, data: &[u8]) -> Result<UploadResult, String> {
    let hash = hex::encode(Sha256::digest(data));
    let ext = Path::new(original_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
        .unwrap_or_default();
    let prefix = &hash[..2];
    let rel = format!("assets/{prefix}/{hash}{ext}");
    let abs = Path::new(data_root).join(&rel);

    if !abs.exists() {
        if let Some(parent) = abs.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
        std::fs::write(&abs, data).map_err(|e| format!("写入文件失败: {e}"))?;
    }

    Ok(UploadResult { original_name: original_name.to_string(), path: rel })
}

/// 解析相对路径为绝对路径（防目录穿越）。无效或越界返回 `None`。
pub fn resolve_asset_path(data_root: &str, rel: &str) -> Option<PathBuf> {
    let root = Path::new(data_root);
    let abs = root.join(rel);
    let canonical_root = root.canonicalize().ok()?;
    let canonical = abs.canonicalize().ok()?;
    if canonical.starts_with(&canonical_root) {
        Some(canonical)
    } else {
        None
    }
}
