//! paths — 工具参数里的路径解析（相对 working_dir，绝对路径原样）。

use std::path::{Path, PathBuf};

/// 相对路径解析到 working_dir，绝对路径原样返回
pub(crate) fn resolve_path(path: &str, working_dir: &Path) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        working_dir.join(p)
    }
}

/// 从 args 提取 path 字段（权限检查在 execute 前，避免完整反序列化）
pub(crate) fn extract_path(args: &serde_json::Value) -> Option<String> {
    args.get("path").and_then(|v| v.as_str()).map(String::from)
}
