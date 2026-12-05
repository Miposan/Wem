//! 文件夹说明书 — AGENTS.md 系列的加载与合并
//!
//! 收集顺序：用户级（数据根/AGENTS.md）→ 仓库根（向上找到最近的 .git）
//! → … → 工作目录。越深越靠后，深者形成覆盖语义；每段带来源路径标注。
//! 每级目录按 .wem/AGENTS.md > AGENTS.md > CLAUDE.md 取第一个命中
//!（兼容 Claude Code 生态的既有文件）。
//! 总量上限 32KB：超大文件截断并注明，防挤占上下文预算。

use std::path::{Path, PathBuf};

/// 说明书总量上限（字节；超出截断）
const MAX_TOTAL_BYTES: usize = 32 * 1024;

/// 单级目录的候选文件名（按优先级）
const DOC_NAMES: &[&str] = &[".wem/AGENTS.md", "AGENTS.md", "CLAUDE.md"];

/// 加载并合并文件夹说明书。无任何文件时返回空串
/// （调用方通常在会话首个 step 加载一次并缓存——说明书在会话期视作稳定）
/// 收集与总量上限在这里，措辞经 PromptText
pub(crate) async fn load(
    working_dir: &Path,
    probe: &std::sync::Arc<dyn super::probe::EnvironmentProbe>,
    prompt: &dyn crate::agent::prompt_text::PromptText,
) -> String {
    let parts = collect(working_dir, probe.as_ref()).await;
    if parts.is_empty() {
        return String::new();
    }

    // 合并 + 总量上限
    let mut entries: Vec<(PathBuf, &str)> = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    for (path, text) in &parts {
        if used >= MAX_TOTAL_BYTES {
            truncated = true;
            break;
        }
        let remaining = MAX_TOTAL_BYTES - used;
        let body = if text.len() > remaining {
            truncated = true;
            &text[..text.floor_char_boundary(remaining)]
        } else {
            text.as_str()
        };
        entries.push((path.clone(), body));
        used += body.len();
    }
    let borrowed: Vec<(&Path, &str)> = entries
        .iter()
        .map(|(path, body)| (path.as_path(), *body))
        .collect();
    prompt.folder_doc(&borrowed, truncated)
}

/// 逐级收集：用户级（数据根）→ 仓库根 → … → 工作目录
async fn collect(
    working_dir: &Path,
    probe: &dyn super::probe::EnvironmentProbe,
) -> Vec<(PathBuf, String)> {
    let mut parts: Vec<(PathBuf, String)> = Vec::new();

    // 用户级（位置由探针给）——跨文件夹的用户偏好（「回答用中文」这类）
    if let Some(user_doc) = probe.user_instructions()
        && let Ok(text) = tokio::fs::read_to_string(&user_doc).await
    {
        parts.push((user_doc, text));
    }

    // 文件夹级：仓库根 → 工作目录，逐级取第一个命中
    for dir in chain_dirs(working_dir, probe) {
        if let Some((path, text)) = read_first_in_dir(&dir).await {
            parts.push((path, text));
        }
    }

    parts
}

/// 说明书覆盖的目录链：仓库根 → … → 工作目录；
/// 仓库根由探针回答；非 git 目录（根即工作目录）只取工作目录自身
///（不向上越界扫无关目录）
fn chain_dirs(working_dir: &Path, probe: &dyn super::probe::EnvironmentProbe) -> Vec<PathBuf> {
    let root = probe.repo_root(working_dir);
    if root == working_dir {
        return vec![working_dir.to_path_buf()];
    }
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

    /// 测试探针：向上找 .git 定仓库根（不起进程、不跑 git）；
    /// 用户级说明书的位置由用例给（None = 没有）
    struct DotGitProbe(Option<PathBuf>);

    impl super::super::probe::EnvironmentProbe for DotGitProbe {
        fn repo_root(&self, dir: &Path) -> PathBuf {
            for ancestor in dir.ancestors() {
                if ancestor.join(".git").exists() {
                    return ancestor.to_path_buf();
                }
            }
            dir.to_path_buf()
        }

        fn folder_name(&self, dir: &Path) -> String {
            dir.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        }

        fn git_status(&self, _: &Path) -> (Option<String>, u32) {
            (None, 0)
        }

        fn user_instructions(&self) -> Option<PathBuf> {
            self.0.clone()
        }
    }

    /// 目录链：有 .git 时截到仓库根（浅→深排序）；无 .git 只取自身
    #[test]
    fn chain_dirs_respects_repo_root() {
        let base = tempfile::tempdir().expect("系统临时目录不可用");
        let root = base.path().join("proj");
        let sub = root.join("crates").join("core");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();

        let chain = chain_dirs(&sub, &DotGitProbe(None));
        assert_eq!(chain, vec![root.clone(), root.join("crates"), sub.clone()]);

        // 无 .git：只取自身
        let plain = base.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(chain_dirs(&plain, &DotGitProbe(None)), vec![plain.clone()]);
    }

    /// 收集：仓库根在前、深目录靠后，每条带来源路径交给文案
    #[tokio::test]
    async fn load_collects_root_first_and_deeper_later() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let root = dir.path();
        let sub = root.join("src");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("AGENTS.md"), "root rules").unwrap();
        std::fs::write(sub.join("AGENTS.md"), "sub rules").unwrap();

        let prompt = crate::tests::TestPrompt::default();
        let probe: std::sync::Arc<dyn super::super::probe::EnvironmentProbe> =
            std::sync::Arc::new(DotGitProbe(None));
        load(&sub, &probe, &prompt).await;
        let (paths, truncated) = &prompt.folder_docs()[0];
        assert!(!truncated);
        assert_eq!(
            paths,
            &vec![root.join("AGENTS.md"), sub.join("AGENTS.md"),],
            "仓库根在前、深目录靠后，每条带来源路径"
        );
    }

    /// 用户级说明书排在最前：位置由探针给，有文件才收
    #[tokio::test]
    async fn user_level_instructions_come_first_when_the_probe_names_one() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let user_doc = dir.path().join("user").join("AGENTS.md");
        std::fs::create_dir_all(user_doc.parent().unwrap()).unwrap();
        std::fs::write(&user_doc, "answer in chinese").unwrap();
        let root = dir.path().join("proj");
        let sub = root.join("src");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("AGENTS.md"), "root rules").unwrap();

        let prompt = crate::tests::TestPrompt::default();
        let probe: std::sync::Arc<dyn super::super::probe::EnvironmentProbe> =
            std::sync::Arc::new(DotGitProbe(Some(user_doc.clone())));
        load(&sub, &probe, &prompt).await;
        let (paths, _) = &prompt.folder_docs()[0];
        assert_eq!(
            paths,
            &vec![user_doc, root.join("AGENTS.md")],
            "用户级在最前，其后仓库根；没有文件的层级不占位"
        );
    }
}
