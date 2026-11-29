//! 文件夹的规范形态 — 同一个目录只认一个字符串

use std::path::{Path, PathBuf};

/// Windows canonicalize 的 UNC 前缀（verbatim 路径），比对前需剥掉
const UNC_PREFIX: &str = "\\\\?\\";

/// 工作目录规范化（canonicalize + 去 Windows UNC 前缀）。
/// 文件夹锚定的唯一形态：所有 folder 写入/比对前必须过这一层
/// （Windows canonicalize 带 verbatim 前缀，与普通绝对路径字符串不相等）。
/// 客户端启动时也算它——两端落到同一个字符串，会话归属才对得上
pub fn normalize_folder(dir: &Path) -> PathBuf {
    match std::fs::canonicalize(dir) {
        Ok(p) => {
            let s = p.to_string_lossy();
            let stripped = s.strip_prefix(UNC_PREFIX).unwrap_or(&s);
            PathBuf::from(stripped)
        }
        Err(_) => dir.to_path_buf(),
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// 规范化剥掉 verbatim 前缀（Windows canonicalize 会带上它）
    #[test]
    fn normalize_strips_verbatim_prefix() {
        let base = tempfile::tempdir().expect("系统临时目录不可用");
        let n = normalize_folder(base.path());
        let s = n.to_string_lossy();
        assert!(!s.starts_with(UNC_PREFIX), "verbatim 前缀应被剥掉: {s}");
        assert!(n.ends_with(base.path().file_name().unwrap()));
    }
}
