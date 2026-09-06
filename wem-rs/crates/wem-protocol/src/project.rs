//! 项目协议 — 项目类型与项目根解析（Codex find_project_root 同源语义）
//!
//! 项目 = 一个工作目录及其所在的仓库；chat_room = 项目下的 AI 对话
//! session 集合及其管理、组织对象（一项目一 chat_room，故 ChatRoom
//! 即项目的对话聚合视图，当前以 workspace 聚合实现，实体化等真实需求）。
//! 类型（ChatRoom）服务 projects.list 聚合 RPC；纯函数
//! （project_root/project_name/normalize_workspace）是三端共用的项目
//! 锚定计算（仅 std，零依赖）。

use serde::{Deserialize, Serialize};

/// 项目 chat_room 的列表形态（projects.list 的行）：该项目 session
/// 集合的聚合摘要
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRoom {
    /// 工作目录绝对路径（项目/chat_room 唯一标识；与 Session.workspace 同源）
    pub workspace: String,
    /// 该 chat_room 的 session 数
    pub session_count: u64,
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

/// git 状态快照（分支 + 未提交变更数）。三端共用：core 环境层（喂给 LLM 的
/// 环境快照）和 TUI header（给人看的分支/脏数）同源，解析只写这一份。
/// 非 git 目录返回 (None, 0)。
pub fn git_status(dir: &std::path::Path) -> (Option<String>, u32) {
    let out = match std::process::Command::new("git")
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

/// wem 全局配置目录（~/.wem；三端一致的 USERPROFILE/HOME 解析）
pub fn wem_home() -> std::path::PathBuf {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    home.join(".wem")
}

/// 全局助手的默认工作区（~/.wem/workspace；相对路径的草稿/临时产物落点，
/// 绝对路径仍可自由触达任意位置——工具层无目录硬限制）
pub fn assistant_workspace() -> std::path::PathBuf {
    wem_home().join("workspace")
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
