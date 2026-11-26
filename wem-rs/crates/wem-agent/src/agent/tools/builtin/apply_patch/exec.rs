//! 落盘执行与定位：编辑守卫 → 快照 → 逐 hunk 匹配 → 写盘，逐文件原子。

use crate::agent::tools::layer::{ToolContext, edit_guard};
use crate::agent::tools::shared::paths::resolve_path;

use super::patch::{FileOp, Hunk};

// ─── 执行器（逐文件原子）──────────────────────────────────────

/// 单个文件操作的结果
pub(super) struct FileResult {
    pub(super) path: String,
    pub(super) success: bool,
    pub(super) message: String,
}

/// 执行所有文件操作，逐文件原子提交。
pub(super) async fn execute_patch(ops: &[FileOp], ctx: &ToolContext) -> Vec<FileResult> {
    let mut results = Vec::new();

    for op in ops {
        let result = match op {
            FileOp::Update { path, hunks } => execute_update(path, hunks, ctx).await,
            FileOp::Add { path, content } => execute_add(path, content, ctx).await,
            FileOp::Delete { path } => execute_delete(path, ctx).await,
        };
        results.push(result);
    }

    results
}

/// 执行 Update：逐 hunk 查找替换，全部成功才写入（文件级原子）。
async fn execute_update(path: &str, hunks: &[Hunk], ctx: &ToolContext) -> FileResult {
    let full_path = resolve_path(path, &ctx.env.working_dir);

    // 「先读后写」：从未读过 → 拒绝；读过但内容变了（fmt 重写 / 别的 agent
    // 动过）→ 刷新指纹继续，由下面的逐 hunk 上下文匹配决定成败
    let refreshed = match edit_guard::refresh_for_patch(ctx, &full_path).await {
        Ok(refreshed) => refreshed,
        Err(msg) => {
            return FileResult {
                path: path.to_string(),
                success: false,
                message: msg,
            };
        }
    };
    // 落盘前存快照（撤销的数据层；本轮首编辑开点、同文件一次）
    (ctx.resources.snapshot)(&full_path);

    // 读取文件内容
    let mut content = match tokio::fs::read_to_string(&full_path).await {
        Ok(c) => c,
        Err(e) => {
            return FileResult {
                path: path.to_string(),
                success: false,
                message: format!("Failed to read: {}", e),
            };
        }
    };
    // 应用前的完整内容副本（成功后计算整文件 diff 输出，供 UI 展示变更）
    let original = content.clone();

    // CRLF 兼容：read_file 输出的行是 LF（剥离 \r），但文件内容可能是 CRLF（Windows）。
    // 检测到 CRLF 时，hunk 的 old/new 文本的 \n 转 \r\n 再匹配，写回保持原格式。
    let crlf = content.contains("\r\n");

    // 逐 hunk 应用（在内存中，不写入磁盘）。失败信息带该 hunk 的首行摘要——
    // 模型能定点修正而不是整文件重猜
    let mut changes = 0;
    for (idx, hunk) in hunks.iter().enumerate() {
        let old = if crlf {
            hunk.old_text.replace('\n', "\r\n")
        } else {
            hunk.old_text.clone()
        };
        let new = if crlf {
            hunk.new_text.replace('\n', "\r\n")
        } else {
            hunk.new_text.clone()
        };
        let head: String = old.lines().next().unwrap_or("").chars().take(60).collect();
        if old.is_empty() {
            return FileResult {
                path: path.to_string(),
                success: false,
                message: format!(
                    "Hunk {}: pure-insert hunk without context — include a few surrounding lines so it can be located",
                    idx + 1
                ),
            };
        }
        let count = content.matches(&old).count();
        if count > 1 {
            return FileResult {
                path: path.to_string(),
                success: false,
                message: format!(
                    "Hunk {} failed: context matches {count} places (ambiguous, starts with: {head:?}). Add more surrounding lines.",
                    idx + 1
                ),
            };
        }
        if count == 1 {
            content = content.replacen(&old, &new, 1);
            changes += 1;
            continue;
        }
        // 精确匹配不到时退一步：忽略行尾空白再找一次。手写的上下文常与
        // 文件的行尾空白（编辑器补的空格、行尾 \t）不一致，而这与语义无关
        match locate_trimmed(&content, &old) {
            Some((start, lines)) => {
                let (from, to) = span_of_lines(&content, start, lines);
                let mut replacement = new.clone();
                if content[from..to].ends_with('\n') && !replacement.ends_with('\n') {
                    replacement.push_str(if crlf { "\r\n" } else { "\n" });
                }
                content.replace_range(from..to, &replacement);
                changes += 1;
            }
            None => {
                return FileResult {
                    path: path.to_string(),
                    success: false,
                    message: format!(
                        "Hunk {} failed: context not found (starts with: {head:?}).{} Re-read the file and retry.",
                        idx + 1,
                        closest_hint(&content, &old)
                    ),
                };
            }
        }
    }

    // 全部 hunk 成功 → 写入磁盘
    match tokio::fs::write(&full_path, &content).await {
        Ok(()) => {
            edit_guard::touch_after_edit(ctx, &full_path).await;
            // 读后被外部改过（fmt / 别的 agent）：补丁仍按当前内容应用成功了，
            // 但要告诉模型一声——它手上的行号可能已经不对
            let note = if refreshed {
                "\n(note: the file was modified after you read it; the patch was applied against the current content)"
            } else {
                ""
            };
            FileResult {
                path: path.to_string(),
                success: true,
                message: format!(
                    "Applied {} hunk(s) in {}:\n{}{note}",
                    changes,
                    path,
                    edit_guard::compute_diff(&original, &content)
                ),
            }
        }
        Err(e) => FileResult {
            path: path.to_string(),
            success: false,
            message: format!("Failed to write: {}", e),
        },
    }
}

// ─── 定位辅助：模糊匹配与失败提示 ─────────────────────────────

/// 忽略行尾空白的定位：返回 (起始行号 0-based, 行数)。
/// 只接受唯一命中——多处命中与精确匹配一样是歧义，交给上层报错。
/// 行尾空白（编辑器补的空格、行尾 \t）与语义无关，不该让整次 patch 失败
fn locate_trimmed(content: &str, old: &str) -> Option<(usize, usize)> {
    let old_lines: Vec<&str> = old.lines().collect();
    if old_lines.is_empty() {
        return None;
    }
    let lines: Vec<&str> = content.lines().collect();
    if old_lines.len() > lines.len() {
        return None;
    }
    let mut hit: Option<usize> = None;
    for start in 0..=lines.len() - old_lines.len() {
        let matches = old_lines
            .iter()
            .zip(&lines[start..start + old_lines.len()])
            .all(|(o, c)| o.trim_end() == c.trim_end());
        if matches {
            if hit.is_some() {
                return None; // 多处命中：不算定位成功
            }
            hit = Some(start);
        }
    }
    hit.map(|start| (start, old_lines.len()))
}

/// 第 start 行到第 start+count 行在原文里的字节区间
fn span_of_lines(content: &str, start: usize, count: usize) -> (usize, usize) {
    let mut offsets = vec![0usize];
    for (i, ch) in content.char_indices() {
        if ch == '\n' {
            offsets.push(i + 1);
        }
    }
    let from = offsets.get(start).copied().unwrap_or(content.len());
    let to = offsets.get(start + count).copied().unwrap_or(content.len());
    (from, to)
}

/// 失败时给一条「最接近的现有行」：按首行的公共前缀找最相似的行，
/// 附行号与原文——模型据此一次改对，而不是整文件重猜
fn closest_hint(content: &str, old: &str) -> String {
    let head = old
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if head.is_empty() {
        return String::new();
    }
    let mut best: Option<(usize, usize, &str)> = None; // (公共前缀长度, 行号, 行文本)
    for (i, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let score = head
            .chars()
            .zip(trimmed.chars())
            .take_while(|(a, b)| a == b)
            .count();
        if best.is_none_or(|(best_score, _, _)| score > best_score) {
            best = Some((score, i + 1, line));
        }
    }
    match best {
        Some((score, line_no, text)) if score >= 4 => {
            let shown: String = text.trim().chars().take(80).collect();
            format!(" closest existing line {line_no}: {shown:?}.")
        }
        _ => String::new(),
    }
}

/// 执行 Add：写入新文件
async fn execute_add(path: &str, content: &str, ctx: &ToolContext) -> FileResult {
    let full_path = resolve_path(path, &ctx.env.working_dir);
    if let Some(parent) = full_path.parent()
        && let Err(e) = tokio::fs::create_dir_all(parent).await
    {
        return FileResult {
            path: path.to_string(),
            success: false,
            message: format!("Failed to create dirs: {}", e),
        };
    }
    // 文件已存在 → 拒绝（Add 语义是新建，不是覆盖）
    if tokio::fs::try_exists(&full_path).await.unwrap_or(false) {
        return FileResult {
            path: path.to_string(),
            success: false,
            message: "File already exists. Use Update File to modify it.".to_string(),
        };
    }
    match tokio::fs::write(&full_path, content).await {
        Ok(()) => {
            edit_guard::touch_after_edit(ctx, &full_path).await;
            FileResult {
                path: path.to_string(),
                success: true,
                message: format!("Created ({} bytes)", content.len()),
            }
        }
        Err(e) => FileResult {
            path: path.to_string(),
            success: false,
            message: format!("Failed to write: {}", e),
        },
    }
}

/// 执行 Delete：删除文件
async fn execute_delete(path: &str, ctx: &ToolContext) -> FileResult {
    let full_path = resolve_path(path, &ctx.env.working_dir);
    // 删除与编辑同一纪律：未读过或被外部改过的文件不能盲删——
    // 守卫保证删的是 agent 看过的那份状态（快照只是撤销兜底）
    if let Err(msg) = edit_guard::verify_before_edit(ctx, &full_path).await {
        return FileResult {
            path: path.to_string(),
            success: false,
            message: msg,
        };
    }
    // 删除前存快照：恢复要能还原被删的文件
    (ctx.resources.snapshot)(&full_path);
    match tokio::fs::remove_file(&full_path).await {
        Ok(()) => {
            // 指纹描述的是已不存在的文件，清掉（外部重建同路径时按「未读过」处理）
            edit_guard::forget_after_delete(ctx, &full_path);
            FileResult {
                path: path.to_string(),
                success: true,
                message: "Deleted".to_string(),
            }
        }
        Err(e) => FileResult {
            path: path.to_string(),
            success: false,
            message: format!("Failed to delete: {}", e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── 定位辅助 ────────────────────────────────────────

    /// 行尾空白不同不该让定位失败；多处命中仍算歧义
    #[test]
    fn trimmed_locate_ignores_trailing_whitespace_only() {
        let content = "fn a() {\n    let x = 1;   \n    x\n}\n";
        assert_eq!(
            locate_trimmed(content, "    let x = 1;\n    x"),
            Some((1, 2)),
            "行尾空白差异应被容忍"
        );
        // 同一段出现两次 → 歧义，不定位
        let dup = "aaa\nbbb\naaa\nbbb\n";
        assert_eq!(locate_trimmed(dup, "aaa\nbbb"), None, "多处命中不定位");
        // 内容真的不同 → 不定位
        assert_eq!(locate_trimmed(content, "    let y = 1;\n    x"), None);
    }

    /// 失败提示给出最接近的现有行与行号
    #[test]
    fn closest_hint_points_at_similar_line() {
        let content = "fn main() {\n    println!(\"hi\");\n}\n";
        let hint = closest_hint(content, "    println!(\"hello\");");
        assert!(hint.contains("line 2"), "{hint}");
        assert!(hint.contains("println"), "{hint}");
    }
}
