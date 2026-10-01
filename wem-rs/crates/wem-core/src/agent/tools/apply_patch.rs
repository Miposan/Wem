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

use super::{
    FsTool, Tool, ToolContext, ToolResult, file_ops::resolve_path, parse_tool_args, schema_for};

/// harness 限制：单个 patch 最大文件数（超过则警告但允许）
const MAX_FILES_PER_PATCH: usize = 20;

// ─── 数据模型 ──────────────────────────────────────────────────

/// 解析后的单个文件操作
#[derive(Debug)]
enum FileOp {
    Update {
        path: String,
        hunks: Vec<Hunk>,
    },
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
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

        if line.trim_start().starts_with("*** End Patch")
            || line.trim_start() == "*** End"
        {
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
    trimmed.strip_prefix(header).map(|rest| rest.trim().to_string())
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
        content_lines.push(line.to_string());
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
            FileOp::Update { path, hunks } => {
                execute_update(path, hunks, ctx).await
            }
            FileOp::Add { path, content } => {
                execute_add(path, content, ctx).await
            }
            FileOp::Delete { path } => {
                execute_delete(path, ctx).await
            }
        };
        results.push(result);
    }

    results
}

/// 执行 Update：逐 hunk 查找替换，全部成功才写入（文件级原子）。
async fn execute_update(path: &str, hunks: &[Hunk], ctx: &ToolContext) -> FileResult {
    let full_path = resolve_path(path, &ctx.env.working_dir);

    // 修改检测：文件被外部改过 → 拒绝（文件不存在 → 后续 read 报错）
    if let Ok(meta) = tokio::fs::metadata(&full_path).await
        && let Ok(mtime) = meta.modified()
        && let Err(msg) = ctx.resources.file_tracker.verify(&ctx.ident.session_id, &full_path, mtime)
    {
        return FileResult {
            path: path.to_string(),
            success: false,
            message: msg,
        };
    }

    // 读取文件内容
    let mut content = match tokio::fs::read_to_string(&full_path).await {
        Ok(c) => c,
        Err(e) => return FileResult {
            path: path.to_string(),
            success: false,
            message: format!("Failed to read: {}", e),
        },
    };
    // 应用前的完整内容副本（成功后计算整文件 diff 输出，供 UI 展示变更）
    let original = content.clone();

    // CRLF 兼容：file_read 输出的行是 LF（剥离 \r），但文件内容可能是 CRLF（Windows）。
    // 检测到 CRLF 时，hunk 的 old/new 文本的 \n 转 \r\n 再匹配，写回保持原格式。
    let crlf = content.contains("\r\n");

    // 逐 hunk 应用（在内存中，不写入磁盘）
    let mut changes = 0;
    for (idx, hunk) in hunks.iter().enumerate() {
        let old = if crlf { hunk.old_text.replace('\n', "\r\n") } else { hunk.old_text.clone() };
        let new = if crlf { hunk.new_text.replace('\n', "\r\n") } else { hunk.new_text.clone() };
        let count = content.matches(&old).count();
        if count == 0 {
            return FileResult {
                path: path.to_string(),
                success: false,
                message: format!(
                    "Hunk {} failed: context not found. Re-read the file and retry.",
                    idx + 1
                ),
            };
        }
        if count > 1 {
            return FileResult {
                path: path.to_string(),
                success: false,
                message: format!(
                    "Hunk {} failed: context matches {} places (ambiguous). Add more surrounding lines.",
                    idx + 1, count
                ),
            };
        }
        content = content.replacen(&old, &new, 1);
        changes += 1;
    }

    // 全部 hunk 成功 → 写入磁盘
    match tokio::fs::write(&full_path, &content).await {
        Ok(()) => {
            // 更新 tracker
            if let Ok(meta) = tokio::fs::metadata(&full_path).await
                && let Ok(mtime) = meta.modified() {
                    ctx.resources.file_tracker.touch(&ctx.ident.session_id, full_path.clone(), mtime);
                }
            FileResult {
                path: path.to_string(),
                success: true,
                message: format!("Applied {} hunk(s) in {}:\n{}", changes, path, compute_diff(&original, &content)),
            }
        }
        Err(e) => FileResult {
            path: path.to_string(),
            success: false,
            message: format!("Failed to write: {}", e),
        },
    }
}

/// 计算行级 unified diff（git 风格：@@ hunk 头 + 行号，含上下文与统计）。
///
/// 输出格式：
///   +N −M                          （统计行）
///   @@ -start,len +start,len @@    （hunk 头，3 行上下文）
///      行号  内容                  （上下文行）
///   -行号  内容                    （删除行）
///   +行号  内容                    （新增行）
///
/// 行号来自 similar 的 old_index/new_index（1-based），
/// 供模型引用"改的是第几行"，也让 UI 渲染更清晰。
fn compute_diff(old: &str, new: &str) -> String {
    use similar::{ChangeTag, TextDiff};
    let diff = TextDiff::from_lines(old, new);
    let mut added = 0u32;
    let mut deleted = 0u32;

    // 先统计变更数
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => deleted += 1,
            ChangeTag::Equal => {}
        }
    }

    let mut out = String::new();
    out.push_str(&format!("+{} −{}", added, deleted));

    // 按 grouped_ops 分 hunk（3 行上下文），每 hunk 输出 git 风格 @@ 头 + 带行号的行
    for group in diff.grouped_ops(3) {
        let first_old = group[0].old_range();
        let first_new = group[0].new_range();
        let old_start = first_old.start + 1;
        let new_start = first_new.start + 1;
        let old_len = group.last().unwrap().old_range().end - first_old.start;
        let new_len = group.last().unwrap().new_range().end - first_new.start;
        out.push_str(&format!("\n@@ -{old_start},{old_len} +{new_start},{new_len} @@"));
        for op in &group {
            for change in diff.iter_changes(op) {
                // 前缀 + 行号（删除行用旧行号、新增行用新行号、上下文行任取）
                let (prefix, lineno) = match change.tag() {
                    ChangeTag::Insert => ('+', change.new_index().map(|i| i + 1).unwrap_or(0)),
                    ChangeTag::Delete => ('-', change.old_index().map(|i| i + 1).unwrap_or(0)),
                    ChangeTag::Equal => (' ', change.old_index().map(|i| i + 1).unwrap_or(0)),
                };
                out.push_str(&format!("\n{prefix}{lineno:>4} {}", change.value().trim_end()));
            }
        }
    }
    out
}

/// 执行 Add：写入新文件
async fn execute_add(path: &str, content: &str, ctx: &ToolContext) -> FileResult {
    let full_path = resolve_path(path, &ctx.env.working_dir);
    if let Some(parent) = full_path.parent()
        && let Err(e) = tokio::fs::create_dir_all(parent).await {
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
            if let Ok(meta) = tokio::fs::metadata(&full_path).await
                && let Ok(mtime) = meta.modified() {
                    ctx.resources.file_tracker.touch(&ctx.ident.session_id, full_path.clone(), mtime);
                }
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
    match tokio::fs::remove_file(&full_path).await {
        Ok(()) => FileResult {
            path: path.to_string(),
            success: true,
            message: "Deleted".to_string(),
        },
        Err(e) => FileResult {
            path: path.to_string(),
            success: false,
            message: format!("Failed to delete: {}", e),
        },
    }
}

// ─── Tool 实现 ────────────────────────────────────────────────

pub struct ApplyPatch;

#[derive(Deserialize, JsonSchema)]
struct ApplyPatchArgs {
    /// The patch text in Codex apply_patch format:
    /// * Begin Patch / * Update File: / * Add File: / * Delete File: / *** End Patch
    patch: String,
}

#[async_trait]
impl Tool for ApplyPatch {
    fn name(&self) -> &str { "apply_patch" }
    fn description(&self) -> &str { "Apply a multi-file patch (add/update/delete files)" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<ApplyPatchArgs>() }
    fn prompt(&self) -> &str {
        "Apply changes to multiple files in one operation using patch format.\n\
         **Format**:\n\
         ```\n\
         *** Begin Patch\n\
         *** Update File: path/to/file\n\
         context line (with leading space)\n\
         -line to remove\n\
         +line to add\n\
         *** Add File: path/to/new/file\n\
         file content here\n\
         *** Delete File: path/to/remove\n\
         *** End Patch\n\
         ```\n\
         **Rules**:\n\
         - `Update File`: include context lines (unchanged) around changes for precise matching.\n\
         - Context must match uniquely — if ambiguous, add more surrounding lines.\n\
         - Files are applied independently: if one fails, others still succeed.\n\
         - You must `file_read` a file before updating it.\n\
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

        // 路径安全检查：所有文件路径必须在 working_dir 内。
        // 注意：starts_with 按组件前缀匹配，<wd>/../outside 会被 .. 绕过（组件序列
        // [wd, .., outside] 前缀匹配 [wd]）——必须先拒绝任何含 .. 组件的路径。
        for op in &ops {
            let p = match op {
                FileOp::Update { path, .. } | FileOp::Add { path, .. } | FileOp::Delete { path } => path,
            };
            let resolved = resolve_path(p, &ctx.env.working_dir);
            if resolved.components().any(|c| c == std::path::Component::ParentDir) {
                return ToolResult::error(format!(
                    "Path '{}' contains '..' (escapes the working directory).",
                    p
                ));
            }
            if !resolved.starts_with(&ctx.env.working_dir) {
                return ToolResult::error(format!(
                    "Path '{}' is outside the working directory. Only files within the working directory can be modified.",
                    p
                ));
            }
        }

        // harness 限制：文件数
        if ops.len() > MAX_FILES_PER_PATCH {
            return ToolResult::error(format!(
                "Patch contains {} files (max {}). Split into smaller patches.",
                ops.len(), MAX_FILES_PER_PATCH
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
            // 部分失败标 error：agent 应重试失败的文件；也计入连续失败保护
            // （否则模型可无限发半失败 patch，MAX_CONSECUTIVE 兜底失效）
            ToolResult::error(format!("{success_count} succeeded, {fail_count} failed.\n{output}"))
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
    fn path_targets(&self, args: &serde_json::Value, working_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let Some(patch) = args.get("patch").and_then(|v| v.as_str()) else {
            return Vec::new();
        };
        parse_patch(patch)
            .unwrap_or_default()
            .into_iter()
            .map(|op| {
                let path = match op {
                    FileOp::Update { path, .. } | FileOp::Add { path, .. } | FileOp::Delete { path } => path,
                };
                resolve_path(&path, working_dir)
            })
            .collect()
    }
}


#[cfg(test)]
mod tests {
    use super::*;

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
                assert!(content.contains("*** This is content"), "content should retain *** lines");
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
    fn parse_context_line_strips_one_space() {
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
                    "context should have 4-space indent after stripping format prefix, got: {}",
                    hunks[0].old_text
                );
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }
}
