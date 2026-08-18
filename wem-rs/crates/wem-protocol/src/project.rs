//! 项目协议 — 项目类型与项目根解析（Codex find_project_root 同源语义）
//!
//! 项目 = 一个工作目录及其所在的仓库。类型（ProjectSummary）服务 projects.list
//! 聚合 RPC；纯函数（project_root/project_name/normalize_workspace）是三端共用的
//! 项目锚定计算（仅 std，零依赖）。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSummary {
    /// 工作目录绝对路径（项目唯一标识；与 ChatRoom.workspace 同源）
    pub workspace: String,
    /// 该项目的房间数
    pub room_count: u64,
    /// 最近活跃时间（ISO 8601，取该组 MAX(updated_at)）
    pub last_active: String,
}

/// 从目录向上找项目根（marker = .git，目录或文件都算——git worktree 的
/// .git 是文件；找不到返回 dir 本身）
pub fn project_root(dir: &std::path::Path) -> std::path::PathBuf {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.join(".git").exists() {
            return d.to_path_buf();
        }
        cur = d.parent();
    }
    dir.to_path_buf()
}

/// 项目名（项目根 basename；根为盘符根/无名时退回整段路径显示）
pub fn project_name(dir: &std::path::Path) -> String {
    let root = project_root(dir);
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

/// Windows canonicalize 的 UNC 前缀（verbatim 路径），比对前需剥掉
const UNC_PREFIX: &str = "\\\\?\\";

/// 工作目录规范化（canonicalize + 去 Windows UNC 前缀）。
/// 项目锚定的唯一形态：所有 workspace 写入/比对前必须过这一层
/// （Windows canonicalize 带 verbatim 前缀，与普通绝对路径字符串不相等）。
pub fn normalize_workspace(dir: &std::path::Path) -> std::path::PathBuf {
    match std::fs::canonicalize(dir) {
        Ok(p) => {
            let s = p.to_string_lossy();
            let stripped = s.strip_prefix(UNC_PREFIX).unwrap_or(&s);
            std::path::PathBuf::from(stripped)
        }
        Err(_) => dir.to_path_buf(),
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 临时目录里造 dir/sub/leaf，在 sub 放 .git，验证 leaf 向上命中 sub
    #[test]
    fn finds_root_upward() {
        let base = std::env::temp_dir().join(format!("wem_proj_{}", std::process::id()));
        let sub = base.join("sub");
        let leaf = sub.join("leaf").join("deep");
        std::fs::create_dir_all(&leaf).unwrap();
        std::fs::create_dir_all(sub.join(".git")).unwrap();

        assert_eq!(project_root(&leaf), sub);
        // marker 上面的目录不被越过：base 不含 .git，从 base 出发返回 base 自身
        std::fs::remove_dir_all(sub.join(".git")).unwrap();
        assert_eq!(project_root(&leaf), leaf);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn git_file_marker_counts() {
        let base = std::env::temp_dir().join(format!("wem_proj_file_{}", std::process::id()));
        let sub = base.join("wt");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../.git/worktrees/wt\n").unwrap();
        assert_eq!(project_root(&sub), sub);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn name_is_basename() {
        let p = PathBuf::from("/a/bc/def");
        assert_eq!(project_name(&p), "def");
    }

    #[test]
    fn normalize_strips_verbatim_prefix() {
        let base = std::env::temp_dir().join(format!("wem_norm_{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let n = normalize_workspace(&base);
        let s = n.to_string_lossy();
        assert!(!s.starts_with(UNC_PREFIX), "verbatim 前缀应被剥掉: {s}");
        assert!(n.ends_with(base.file_name().unwrap()));
        std::fs::remove_dir_all(&base).ok();
    }
}
