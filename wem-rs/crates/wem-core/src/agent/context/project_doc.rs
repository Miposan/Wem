//! 项目说明书 — AGENTS.md 系列的加载与合并（05-behavior 设计四）
//!
//! 收集顺序：用户级（数据根/AGENTS.md）→ 项目根（向上找到最近的 .git）
//! → … → 工作目录。越深越靠后，深者形成覆盖语义；每段带来源路径标注。
//! 每级目录按 .wem/AGENTS.md > AGENTS.md > CLAUDE.md 取第一个命中
//!（兼容 Claude Code 生态的既有文件）。
//! 总量上限 32KB：超大文件截断并注明，防挤占上下文预算。

use std::path::{Path, PathBuf};

/// 说明书总量上限（字节；超出截断）
const MAX_TOTAL_BYTES: usize = 32 * 1024;

/// 单级目录的候选文件名（按优先级）
const DOC_NAMES: &[&str] = &[".wem/AGENTS.md", "AGENTS.md", "CLAUDE.md"];

/// 加载并合并项目说明书。无任何文件时返回空串
/// （调用方通常在会话首个 step 加载一次并缓存——说明书在会话期视作稳定）
pub(crate) async fn load(working_dir: &Path) -> String {
    let mut parts: Vec<(PathBuf, String)> = Vec::new();

    // 用户级：数据根（~/.wem/AGENTS.md）——跨项目的用户偏好（「回答用中文」这类）
    let user_doc = wem_protocol::paths::data_root().join("AGENTS.md");
    if let Ok(text) = tokio::fs::read_to_string(&user_doc).await {
        parts.push((user_doc, text));
    }

    // 项目级：项目根 → 工作目录，逐级取第一个命中
    for dir in chain_dirs(working_dir) {
        if let Some((path, text)) = read_first_in_dir(&dir).await {
            parts.push((path, text));
        }
    }

    if parts.is_empty() {
        return String::new();
    }

    // 合并 + 总量上限
    let mut out = String::from("## Project Instructions\n");
    let mut used = 0usize;
    let mut truncated = false;
    for (path, text) in parts {
        if used >= MAX_TOTAL_BYTES {
            truncated = true;
            break;
        }
        let remaining = MAX_TOTAL_BYTES - used;
        let body = if text.len() > remaining {
            truncated = true;
            &text[..text.floor_char_boundary(remaining)]
        } else {
            &text
        };
        out.push_str(&format!("\n### {}\n{}\n", path.display(), body.trim_end()));
        used += body.len();
    }
    if truncated {
        out.push_str("\n[truncated: instructions exceed 32 KB total]\n");
    }
    out
}

/// 说明书覆盖的目录链：项目根（最近的 .git）→ … → 工作目录；
/// 非 git 目录只取工作目录自身（不向上越界扫无关目录）
fn chain_dirs(working_dir: &Path) -> Vec<PathBuf> {
    let mut root: Option<PathBuf> = None;
    for dir in working_dir.ancestors() {
        if dir.join(".git").exists() {
            root = Some(dir.to_path_buf());
            break;
        }
    }
    let Some(root) = root else {
        return vec![working_dir.to_path_buf()];
    };
    let mut chain: Vec<PathBuf> = Vec::new();
    let mut cur = Some(working_dir);
    while let Some(dir) = cur {
        chain.push(dir.to_path_buf());
        if dir == root {
            break;
        }
        cur = dir.parent();
    }
    chain.reverse();
    chain
}

/// 单级目录取第一个命中的说明书（.wem/ 下优先，其次 AGENTS.md，再次 CLAUDE.md）
async fn read_first_in_dir(dir: &Path) -> Option<(PathBuf, String)> {
    for name in DOC_NAMES {
        let path = dir.join(name);
        if let Ok(text) = tokio::fs::read_to_string(&path).await {
            return Some((path, text));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 目录链：有 .git 时截到项目根（浅→深排序）；无 .git 只取自身
    #[test]
    fn chain_dirs_respects_project_root() {
        let base = std::env::temp_dir().join("wem_pdoc_chain");
        let root = base.join("proj");
        let sub = root.join("crates").join("core");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();

        let chain = chain_dirs(&sub);
        assert_eq!(chain, vec![root.clone(), root.join("crates"), sub.clone()]);

        // 无 .git：只取自身
        let plain = std::env::temp_dir().join("wem_pdoc_plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(chain_dirs(&plain), vec![plain.clone()]);

        std::fs::remove_dir_all(&base).ok();
        std::fs::remove_dir_all(&plain).ok();
    }

    /// 合并：深目录靠后、来源标注、总量截断
    #[tokio::test]
    async fn load_merges_with_source_headers() {
        let root = std::env::temp_dir().join("wem_pdoc_merge");
        let sub = root.join("src");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("AGENTS.md"), "root rules").unwrap();
        std::fs::write(sub.join("AGENTS.md"), "sub rules").unwrap();

        let merged = load(&sub).await;
        let root_pos = merged.find("root rules").expect("含根规则");
        let sub_pos = merged.find("sub rules").expect("含子目录规则");
        assert!(root_pos < sub_pos, "深者靠后: {merged}");
        assert!(merged.contains("AGENTS.md"), "带来源标注");

        std::fs::remove_dir_all(&root).ok();
    }
}
