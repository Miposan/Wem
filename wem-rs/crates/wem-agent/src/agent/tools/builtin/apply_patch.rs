//! Apply Patch — Codex 风格的多文件补丁工具
//!
//! 一个 patch 文本描述对多个文件的增/删/改，原子提交（逐文件：同一文件内
//! 所有 hunks 要么全成功要么全回滚；跨文件独立，部分成功不回滚已应用文件）。
//!
//! 格式：
//! ```text
//! *** Begin Patch
//! *** Update File: src/main.rs
//!  fn main() {
//! -    println!("hello");
//! +    println!("world");
//!  }
//! *** Add File: src/new.rs
//! fn new_fn() {}
//! *** Delete File: src/old.rs
//! *** End Patch
//! ```

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::layer::{
    FsTool, Tool, ToolContext, ToolResult, edit_guard, parse_tool_args, schema_for,
};
use crate::agent::tools::shared::paths::resolve_path;

/// harness 限制：单个 patch 最大文件数（超过直接拒绝，提示拆包）
const MAX_FILES_PER_PATCH: usize = 20;

// ─── 数据模型 ──────────────────────────────────────────────────

/// 解析后的单个文件操作
#[derive(Debug)]
enum FileOp {
    Update { path: String, hunks: Vec<Hunk> },
    Add { path: String, content: String },
    Delete { path: String },
}

/// 一个 hunk：在文件中找到 old_text，替换为 new_text。
/// old_text 和 new_text 都包含上下文行（用于精确定位 + 唯一性）。
#[derive(Debug)]
struct Hunk {
    old_text: String,
    new_text: String,
}

// ─── Patch 解析器 ─────────────────────────────────────────────

/// 解析 patch 文本，返回文件操作列表。
fn parse_patch(patch: &str) -> Result<Vec<FileOp>, String> {
    let lines: Vec<&str> = patch.lines().collect();
    let mut ops = Vec::new();
    let mut i = 0;

    // 跳过 *** Begin Patch
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == "*** Begin Patch" {
            i += 1;
            break;
        }
        if trimmed.starts_with("*** Update File:")
            || trimmed.starts_with("*** Add File:")
            || trimmed.starts_with("*** Delete File:")
        {
            break; // 没有 Begin Patch 头也允许
        }
        if !trimmed.is_empty() {
            break;
        }
        i += 1;
    }

    while i < lines.len() {
        let line = lines[i];

        if line.trim_start().starts_with("*** End Patch") || line.trim_start() == "*** End" {
            break;
        }

        if let Some(path) = parse_header(line, "*** Update File:") {
            let (hunks, next) = parse_update_hunks(&lines, i + 1);
            if hunks.is_empty() {
                return Err(format!("Update File {} has no hunks", path));
            }
            ops.push(FileOp::Update { path, hunks });
            i = next;
        } else if let Some(path) = parse_header(line, "*** Add File:") {
            let (content, next) = parse_add_content(&lines, i + 1);
            ops.push(FileOp::Add { path, content });
            i = next;
        } else if let Some(path) = parse_header(line, "*** Delete File:") {
            ops.push(FileOp::Delete { path });
            i += 1;
        } else {
            i += 1; // 跳过无法识别的行
        }
    }

    if ops.is_empty() {
        return Err("Patch contains no file operations".to_string());
    }
    Ok(ops)
}

/// 从 *** Header: path 行提取 path
fn parse_header(line: &str, header: &str) -> Option<String> {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix(header)
        .map(|rest| rest.trim().to_string())
}

/// patch 涉及的目标文件清单（按出现序去重）。只认文件操作头、不校验
/// hunks——压缩摘要用它提取「动过哪些文件」这一既成事实，patch 是否
/// 合法可执行与事实记录无关
pub(crate) fn patch_targets(patch: &str) -> Vec<String> {
    const HEADERS: [&str; 3] = ["*** Update File:", "*** Add File:", "*** Delete File:"];
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in patch.lines() {
        let Some(path) = HEADERS.into_iter().find_map(|h| parse_header(line, h)) else {
            continue;
        };
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

/// 解析 Update File 的 hunks，返回 (hunks, next_line_index)
fn parse_update_hunks(lines: &[&str], start: usize) -> (Vec<Hunk>, usize) {
    let mut hunks = Vec::new();
    let mut i = start;
    let mut current_old: Vec<String> = Vec::new();
    let mut current_new: Vec<String> = Vec::new();

    // 原始行序遍历：context → 两个列表都加；- → 只加 old；+ → 只加 new
    while i < lines.len() {
        let line = lines[i];

        // 遇到下一个文件操作头或 End Patch → 结束
        if line.starts_with("*** Update File:")
            || line.starts_with("*** Add File:")
            || line.starts_with("*** Delete File:")
            || line.starts_with("*** End Patch")
            || line.starts_with("*** End")
        {
            break;
        }

        // @@ 分隔符：当前 hunk 结束，开始新 hunk
        if line == "@@" {
            if !current_old.is_empty() || !current_new.is_empty() {
                hunks.push(Hunk {
                    old_text: current_old.join("\n"),
                    new_text: current_new.join("\n"),
                });
                current_old.clear();
                current_new.clear();
            }
            i += 1;
            continue;
        }

        // 解析行类型
        if let Some(content) = line.strip_prefix('-') {
            current_old.push(content.to_string());
        } else if let Some(content) = line.strip_prefix('+') {
            current_new.push(content.to_string());
        } else {
            // context 行：strip 一个前导空格（diff 格式约定）
            let content = line.strip_prefix(' ').unwrap_or(line);
            current_old.push(content.to_string());
            current_new.push(content.to_string());
        }
        i += 1;
    }

    // 最后一个 hunk
    if !current_old.is_empty() || !current_new.is_empty() {
        hunks.push(Hunk {
            old_text: current_old.join("\n"),
            new_text: current_new.join("\n"),
        });
    }

    (hunks, i)
}

/// 解析 Add File 的内容，返回 (content, next_line_index)
fn parse_add_content(lines: &[&str], start: usize) -> (String, usize) {
    let mut content_lines = Vec::new();
    let mut i = start;

    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("*** Update File:")
            || line.starts_with("*** Add File:")
            || line.starts_with("*** Delete File:")
            || line.starts_with("*** End Patch")
            || line.starts_with("*** End")
        {
            break;
        }
        // 剥前导 '+'（codex 语法要求每行带 +；无 + 的写法也接受）
        content_lines.push(line.strip_prefix('+').unwrap_or(line).to_string());
        i += 1;
    }

    // 去掉尾部空行
    while matches!(content_lines.last(), Some(l) if l.is_empty()) {
        content_lines.pop();
    }

    (content_lines.join("\n"), i)
}

// ─── 执行器（逐文件原子）──────────────────────────────────────

/// 单个文件操作的结果
struct FileResult {
    path: String,
    success: bool,
    message: String,
}

/// 执行所有文件操作，逐文件原子提交。
async fn execute_patch(ops: &[FileOp], ctx: &ToolContext) -> Vec<FileResult> {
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

// ─── Tool 实现 ────────────────────────────────────────────────

pub(crate) struct ApplyPatch;

#[derive(Deserialize, JsonSchema)]
struct ApplyPatchArgs {
    /// The patch text in Codex apply_patch format:
    /// * Begin Patch / * Update File: / * Add File: / * Delete File: / *** End Patch
    patch: String,
}

#[async_trait]
impl Tool for ApplyPatch {
    fn name(&self) -> &str {
        "apply_patch"
    }
    fn description(&self) -> &str {
        "Apply one multi-file patch (add/update/delete files in a single call)"
    }
    fn input_schema(&self) -> serde_json::Value {
        schema_for::<ApplyPatchArgs>()
    }
    fn prompt(&self) -> &str {
        "Apply changes to multiple files in one operation using patch format.\n\
         **Format**:\n\
         ```\n\
         *** Begin Patch\n\
         *** Update File: path/to/file\n\
         context line (with leading workspace)\n\
         -line to remove\n\
         +line to add\n\
         *** Add File: path/to/new/file\n\
         file content here\n\
         *** Delete File: path/to/remove\n\
         *** End Patch\n\
         ```\n\
         **Rules**:\n\
         - One call, many files: put every edit of one change into the same patch. Do not split \
         related edits across separate apply_patch calls.\n\
         - `Update File`: include context lines (unchanged) around changes for precise matching.\n\
         - Context must match uniquely — if ambiguous, add more surrounding lines.\n\
         - Files are applied independently: if one fails, others still succeed.\n\
         - You must `read_file` a file before updating it.\n\
         - Multiple hunks in one file: separate with `@@` on its own line."
    }

    fn summary(&self, _args: &serde_json::Value, result: &ToolResult) -> String {
        // 结果正文首行是「Applied N file(s):」或错误信息，摘要直接取头部
        let first = result.content.lines().next().unwrap_or("(empty)");
        let head = first.floor_char_boundary(first.len().min(120));
        if result.is_error() {
            format!("应用补丁失败：{}", &first[..head])
        } else {
            head.to_string()
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: ApplyPatchArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };

        // 解析 patch
        let ops = match parse_patch(&args.patch) {
            Ok(o) => o,
            Err(e) => return ToolResult::error(format!("Patch parse error: {}", e)),
        };

        // 路径边界不放工具里：编辑不硬绑工作目录——全局助手要改任意文件夹文件，
        // read_file/write_file 本就按绝对路径可达。越界由权限引擎的危险路径
        // 检查兜底：工具把全部目标路径交给引擎（path_targets），判定与执行
        // 共用同一条路径解析（edit_guard 头注释同此约定）。

        // harness 限制：文件数
        if ops.len() > MAX_FILES_PER_PATCH {
            return ToolResult::error(format!(
                "Patch contains {} files (max {}). Split into smaller patches.",
                ops.len(),
                MAX_FILES_PER_PATCH
            ));
        }

        // 执行（逐文件原子）
        let results = execute_patch(&ops, ctx).await;

        // 汇总结果
        let mut output = String::new();
        let success_count = results.iter().filter(|r| r.success).count();
        let fail_count = results.len() - success_count;

        for r in &results {
            let icon = if r.success { "✅" } else { "❌" };
            output.push_str(&format!("{} {} — {}\n", icon, r.path, r.message));
        }

        if fail_count > 0 {
            output.push_str(&format!(
                "\n{} succeeded, {} failed. Re-read failed files and retry.",
                success_count, fail_count
            ));
        }

        if fail_count > 0 {
            // 有失败就标 error：agent 应重试失败的文件；也计入连续失败保护
            // （否则模型可无限发半失败 patch，MAX_CONSECUTIVE 兜底失效）
            // 计数与「怎么重试」只在 output 尾部说一遍，头里不重复。
            // 头一句按事实说：全失败是 failed，部分成功才是 partially applied
            let head = if success_count == 0 {
                "Patch failed:"
            } else {
                "Patch partially applied:"
            };
            ToolResult::error(format!("{head}\n{output}"))
        } else {
            ToolResult::ok(format!(
                "All {} file(s) updated successfully.\n{}",
                success_count, output
            ))
        }
    }
}

/// 路径声明：从补丁正文提取全部目标路径（一个补丁可改多个文件）。
/// 与 execute 共用同一个 parse_patch——判定看到的和执行写到的是同一组路径。
impl FsTool for ApplyPatch {
    fn path_targets(
        &self,
        args: &serde_json::Value,
        working_dir: &std::path::Path,
    ) -> Vec<std::path::PathBuf> {
        let Some(patch) = args.get("patch").and_then(|v| v.as_str()) else {
            return Vec::new();
        };
        parse_patch(patch)
            .unwrap_or_default()
            .into_iter()
            .map(|op| {
                let path = match op {
                    FileOp::Update { path, .. }
                    | FileOp::Add { path, .. }
                    | FileOp::Delete { path } => path,
                };
                resolve_path(&path, working_dir)
            })
            .collect()
    }
}

pub(crate) fn register(reg: &crate::agent::tools::layer::registry::ToolRegistry) {
    reg.register_fs(ApplyPatch);
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── 执行器（需要文件系统）──────────────────────────

    /// 读后被外部改过（fmt 重写 / 别的 agent 动过）不再一律拒绝：补丁按
    /// 当前内容做上下文匹配，匹配得上就应用，并在结果里提示一句。
    /// 「从未读过」仍是硬拒——那是「先读后写」纪律本身
    #[tokio::test]
    async fn patch_after_external_modification_applies() {
        let dir = std::env::temp_dir().join(format!("wem_patch_refresh_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("a.txt");
        std::fs::write(&target, "alpha\nbeta\n").unwrap();
        let ctx = crate::agent::tools::layer::test_support::test_ctx(&dir);

        // 模拟 read_file 记过指纹
        let bytes = std::fs::read(&target).unwrap();
        ctx.resources.file_tracker.touch(
            "main",
            &target,
            &ctx.env.working_dir,
            bytes.len() as u64,
            crate::agent::tools::layer::file_tracker::content_hash(&bytes),
        );

        // 外部重写（格式化工具的典型效果：文件变了、要改的那几行还在）
        std::fs::write(&target, "alpha\nbeta\ngamma\n").unwrap();

        let patch = "*** Begin Patch\n*** Update File: a.txt\n-alpha\n+ALPHA\n*** End Patch";
        let r = ApplyPatch
            .execute(serde_json::json!({ "patch": patch }), &ctx)
            .await;
        assert!(!r.is_error(), "外部改过应放行: {}", r.content);
        assert!(
            r.content.contains("modified after you read"),
            "要提示文件被外部改过: {}",
            r.content
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "ALPHA\nbeta\ngamma\n"
        );

        // 从未读过的文件仍拒
        let other = dir.join("fresh.txt");
        std::fs::write(&other, "x\n").unwrap();
        let patch = "*** Begin Patch\n*** Update File: fresh.txt\n-x\n+y\n*** End Patch";
        let r = ApplyPatch
            .execute(serde_json::json!({ "patch": patch }), &ctx)
            .await;
        assert!(r.is_error(), "未读过仍应拒绝");
        assert!(r.content.contains("has not been read"), "{}", r.content);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 删除与编辑同一纪律：未读过的文件拒绝删除（原样保留）；
    /// 读过（touch）后放行，删除成功后追踪条目随之消失
    #[tokio::test]
    async fn delete_requires_read_and_clears_tracker() {
        let dir = std::env::temp_dir().join(format!("wem_del_guard_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("old.txt");
        std::fs::write(&target, "bye\n").unwrap();
        let ctx = crate::agent::tools::layer::test_support::test_ctx(&dir);
        let patch = "*** Begin Patch\n*** Delete File: old.txt\n*** End Patch";

        // 未读过：拒绝删除，文件原样保留
        let r = ApplyPatch
            .execute(serde_json::json!({ "patch": patch }), &ctx)
            .await;
        assert!(r.is_error(), "未读过应拒绝删除");
        assert!(r.content.contains("has not been read"), "{}", r.content);
        assert!(target.exists(), "被拒的删除不得动文件");

        // 标记读过 → 删除成功，追踪条目随删除消失（verify 回到「未读过」）
        let bytes = std::fs::read(&target).unwrap();
        ctx.resources.file_tracker.touch(
            "main",
            &target,
            &ctx.env.working_dir,
            bytes.len() as u64,
            crate::agent::tools::layer::file_tracker::content_hash(&bytes),
        );
        let r = ApplyPatch
            .execute(serde_json::json!({ "patch": patch }), &ctx)
            .await;
        assert!(!r.is_error(), "读过应放行: {}", r.content);
        assert!(!target.exists());
        assert!(
            ctx.resources
                .file_tracker
                .verify("main", &target, &ctx.env.working_dir, 4, 4)
                .is_err(),
            "删除后条目应被清掉"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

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

    // ─── 解析器测试 ──────────────────────────────────────

    #[test]
    fn parse_basic_update() {
        let patch = "*** Begin Patch\n\
*** Update File: src/main.rs\n\
 fn main() {\n\
-    println!(\"hello\");\n\
+    println!(\"world\");\n\
 }\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FileOp::Update { path, hunks } => {
                assert_eq!(path, "src/main.rs");
                assert_eq!(hunks.len(), 1);
                assert!(hunks[0].old_text.contains("println!(\"hello\")"));
                assert!(hunks[0].new_text.contains("println!(\"world\")"));
                // 上下文行应在 old 和 new 中都存在
                assert!(hunks[0].old_text.contains("fn main() {"));
                assert!(hunks[0].new_text.contains("fn main() {"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn parse_multiple_hunks() {
        let patch = "*** Begin Patch\n\
*** Update File: src/lib.rs\n\
 fn a() {\n\
-old;\n\
+new;\n\
}\n\
@@\n\
 fn b() {\n\
-old2;\n\
+new2;\n\
}\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                assert_eq!(hunks.len(), 2, "should have 2 hunks separated by @@");
                assert!(hunks[0].old_text.contains("old;"));
                assert!(hunks[1].old_text.contains("old2;"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn parse_add_file() {
        let patch = "*** Begin Patch\n\
*** Add File: new.txt\n\
hello world\n\
line 2\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FileOp::Add { path, content } => {
                assert_eq!(path, "new.txt");
                assert_eq!(content, "hello world\nline 2");
            }
            other => panic!("expected Add, got {:?}", other),
        }
    }

    #[test]
    fn parse_delete_file() {
        let patch = "*** Begin Patch\n\
*** Delete File: old.txt\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FileOp::Delete { path } => assert_eq!(path, "old.txt"),
            other => panic!("expected Delete, got {:?}", other),
        }
    }

    #[test]
    fn parse_multi_file_patch() {
        let patch = "*** Begin Patch\n\
*** Update File: a.rs\n\
-x\n\
+y\n\
*** Add File: b.rs\n\
new content\n\
*** Delete File: c.rs\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 3);
        assert!(matches!(&ops[0], FileOp::Update { path, .. } if path == "a.rs"));
        assert!(matches!(&ops[1], FileOp::Add { path, .. } if path == "b.rs"));
        assert!(matches!(&ops[2], FileOp::Delete { path } if path == "c.rs"));
    }

    #[test]
    fn parse_pure_addition() {
        // 只有 + 行（纯新增，无删除）
        let patch = "*** Begin Patch\n\
*** Update File: src/main.rs\n\
 fn main() {\n\
+    // new comment\n\
 }\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                // old_text 只有上下文行（无 - 行）
                assert!(hunks[0].old_text.contains("fn main() {"));
                assert!(!hunks[0].old_text.contains("// new comment"));
                // new_text 包含新增行
                assert!(hunks[0].new_text.contains("// new comment"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn parse_pure_removal() {
        // 只有 - 行（纯删除，无新增）
        let patch = "*** Begin Patch\n\
*** Update File: src/main.rs\n\
 fn main() {\n\
-    // stale comment\n\
 }\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                assert!(hunks[0].old_text.contains("// stale comment"));
                assert!(!hunks[0].new_text.contains("// stale comment"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn parse_content_with_stars() {
        // 文件内容包含 *** 开头的行——不应被误认为 header（code review #3/#4 修复验证）
        let patch = "*** Begin Patch\n\
*** Add File: notes.md\n\
*** This is content\n\
*** not a header\n\
real content\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Add { content, .. } => {
                assert!(
                    content.contains("*** This is content"),
                    "content should retain *** lines"
                );
                assert!(content.contains("*** not a header"));
                assert!(content.contains("real content"));
            }
            other => panic!("expected Add, got {:?}", other),
        }
    }

    #[test]
    fn parse_content_with_at_at() {
        // 文件内容包含 @@ —— context 行 " @@" 不应被误认为 hunk 分隔符
        let patch = "*** Begin Patch
*** Update File: test.rs
 line1
- old
+ new
 @@
 line3
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                assert_eq!(hunks.len(), 1, "' @@' is context, not separator");
                assert!(hunks[0].old_text.contains("@@"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn parse_empty_patch_errors() {
        assert!(parse_patch("*** Begin Patch\n*** End Patch").is_err());
    }

    /// 目标清单只认文件操作头：三种头都收、按出现序去重、正文里的
    /// *** 行不误判、非法 patch（无 hunks）照样能提出事实
    #[test]
    fn patch_targets_lists_file_headers_only() {
        let patch = "*** Begin Patch\n\
*** Update File: a.rs\n\
 -old\n\
 +new\n\
*** Add File: b.rs\n\
content\n\
*** Delete File: a.rs\n\
*** End Patch";
        assert_eq!(
            patch_targets(patch),
            vec!["a.rs", "b.rs"],
            "同文件去重且保序"
        );

        // 缺 Begin/End 头、Update 无 hunks（执行会拒绝）——事实提取不受影响
        assert_eq!(
            patch_targets("*** Update File: c.rs"),
            vec!["c.rs"],
            "不校验可执行性"
        );
        assert!(patch_targets("plain text\nno headers").is_empty());
    }

    #[test]
    fn parse_no_begin_header_ok() {
        // 没有 *** Begin Patch 头也应该能解析
        let patch = "*** Update File: a.rs\n\
-x\n\
+y";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
    }

    #[test]
    fn parse_context_line_strips_one_workspace() {
        // context 行前导空格是格式约定，应被 strip 一个
        let patch = "*** Begin Patch
*** Update File: a.rs
     indented_code();
-old;
+new;
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                assert!(
                    hunks[0].old_text.contains("    indented_code();"),
                    "context should have 4-workspace indent after stripping format prefix, got: {}",
                    hunks[0].old_text
                );
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }
}
