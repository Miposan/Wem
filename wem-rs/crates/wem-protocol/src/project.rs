//! 项目协议 — 跨进程的项目形状与约定
//!
//! 这里只有两类内容，共同点是**多端必须一致**：
//! - 形状：ProjectSummary（projects.list 的行）、WorkspaceInfo（workspace.info 的返回）；
//! - 约定：workspace 的规范化形态、wem 的家目录、全局助手的默认工作区。
//!
//! 采集动作不在这里——跑 git、向上找项目根是内核的业务（内核采集一次，
//! 模型与客户端共用同一份结果）。客户端要这些信息时经 workspace.info 取。

use serde::{Deserialize, Serialize};

/// 项目汇总行（projects.list 的行）：该项目会话集合的聚合摘要
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSummary {
    /// 工作目录绝对路径（项目的唯一标识；与 Session.workspace 同源）
    pub workspace: String,
    /// 该项目的会话数
    pub session_count: u64,
    /// 最近活跃时间（ISO 8601，取该组 MAX(updated_at)）
    pub last_active: String,
}

/// 工作区信息（workspace.info 的返回）：客户端展示用——项目名、当前分支、
/// 未提交变更数。数据由内核采集（同一份也进模型的环境快照），客户端不再
/// 自己跑 git。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    /// 项目名（项目根 basename；非 git 目录退回目录名）
    pub name: String,
    /// 当前分支；非 git 目录为 None
    pub git_branch: Option<String>,
    /// 未提交变更数
    pub git_dirty: u32,
}

/// Windows canonicalize 的 UNC 前缀（verbatim 路径），比对前需剥掉
const UNC_PREFIX: &str = "\\\\?\\";

/// 工作目录规范化（canonicalize + 去 Windows UNC 前缀）。
/// 项目锚定的唯一形态：所有 workspace 写入/比对前必须过这一层
/// （Windows canonicalize 带 verbatim 前缀，与普通绝对路径字符串不相等）。
/// 客户端启动时也算它——两端落到同一个字符串，会话归属才对得上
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

/// wem 全局配置目录（~/.wem；多端一致的 USERPROFILE/HOME 解析）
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

    /// 规范化剥掉 verbatim 前缀（Windows canonicalize 会带上它）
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
