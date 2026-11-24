//! 项目与 git 采集 — 内核侧的本机事实
//!
//! 这些是**采集动作**（跑 git、向上找项目根），属于内核的业务：环境快照
//! 由内核采集后再给模型与客户端用，客户端不自己跑 git——界面里没有业务。
//! 客户端要这些信息时经 RPC 取（见 daemon 的 workspace.info）。
//!
//! 跨进程必须一致的**约定**（workspace 规范化、数据根、配置文件名）不在这
//! 里，它们在 wem-protocol：约定只写一份，两端遵守同一份。

use std::process::Command;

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

/// git 状态快照（分支 + 未提交变更数）。非 git 目录返回 (None, 0)。
///
/// 只在内核侧解析一份：环境快照（喂模型）与客户端展示（经 RPC）同源，
/// 不存在「两端各跑一次 git」。
pub fn git_status(dir: &std::path::Path) -> (Option<String>, u32) {
    let out = match Command::new("git")
        .args(["status", "-b", "--porcelain"])
        .current_dir(dir)
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return (None, 0),
    };
    let s = String::from_utf8_lossy(&out.stdout);
    let mut lines = s.lines();
    let branch = lines.next().and_then(|h| {
        h.strip_prefix("## ").map(|r| {
            let name = r.split("...").next().unwrap_or(r);
            name.split_whitespace().next().unwrap_or(name).to_string()
        })
    });
    let dirty = lines.filter(|l| !l.is_empty()).count() as u32;
    (branch, dirty)
}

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

    /// worktree 的 .git 是文件，同样算 marker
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
}
