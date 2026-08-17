//! FileOps — 文件系统工具
//!
//! 三个工具 override path_target（供权限引擎做危险路径检查 + 路径规则匹配）。
//! FileRead override is_read_only = true；FileWrite/FileEdit 用分类默认（写）。
//! 所有路径相对 working_dir 解析（修复早期直接用进程 cwd 的 bug）。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolCategory, ToolContext, ToolResult, schema_for};
use wem_protocol::message::ContentBlock;

/// 相对路径解析到 working_dir，绝对路径原样返回
pub fn resolve_path(path: &str, working_dir: &Path) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() { p.to_path_buf() } else { working_dir.join(p) }
}

/// 从 args 提取 path 字段（权限检查在 execute 前，避免完整反序列化）
fn extract_path(args: &serde_json::Value) -> Option<PathBuf> {
    args.get("path").and_then(|v| v.as_str()).map(PathBuf::from)
}

// ─── FileRead ──────────────────────────────────────────────────

pub struct FileRead;

#[derive(Deserialize, JsonSchema)]
struct FileReadArgs {
    /// File path (absolute or relative to working dir)
    path: String,
    /// Start line (1-based, default 1)
    #[serde(default)]
    offset: Option<usize>,
    /// Max lines to read (default all)
    #[serde(default)]
    limit: Option<usize>,
}

#[async_trait]
impl Tool for FileRead {
    fn name(&self) -> &str { "file_read" }
    fn description(&self) -> &str { "Read file content with line numbers" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<FileReadArgs>() }
    fn prompt(&self) -> &str {
        "Read file content from disk, returned with line numbers.\n\
         **When to use**: Inspect file content before editing, or answer questions about files.\n\
         **Tips**:\n\
         - Paths are relative to the working dir, or absolute.\n\
         - Use `offset` and `limit` to read specific line ranges for large files.\n\
         - Output format: `<line_no>\\t<content>` (1-based). Reference line numbers when using file_edit.\n\
         - Image files (png/jpg/jpeg/gif/webp) are returned as images (max 3.75 MB),\n\
           viewable by multimodal models; offset/limit do not apply to them.\n\
         - Always read before editing to ensure accurate changes."
    }
    fn category(&self) -> ToolCategory { ToolCategory::Filesystem }
    fn is_read_only(&self, _: &serde_json::Value) -> bool { true }
    fn path_target(&self, args: &serde_json::Value) -> Option<PathBuf> { extract_path(args) }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: FileReadArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let path = resolve_path(&args.path, &ctx.working_dir);
        // 图片文件走多模态通道：不读文本（会 invalid utf-8 报错），返回摘要 + 图片块，
        // 多模态模型直接看图、纯文本模型至少拿到文件信息
        if ContentBlock::image_media_type(&path.to_string_lossy()).is_some() {
            return read_image(&path).await;
        }
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            Err(e) => return ToolResult::error(format!("Failed to read {}: {}", path.display(), e)),
        };
        let lines: Vec<&str> = content.lines().collect();
        let start = args.offset.unwrap_or(1).saturating_sub(1); // 1-based → 0-based
        let end = args.limit.map(|l| (start + l).min(lines.len())).unwrap_or(lines.len());
        if start >= lines.len() {
            return ToolResult::ok("(empty range)");
        }
        // 行号格式：4 位右对齐 + tab + 内容（真实行号，从 start+1 起）
        let mut out = String::new();
        for (i, line) in lines[start..end].iter().enumerate() {
            out.push_str(&format!("{:>4}\t{}\n", start + i + 1, line));
        }
        // 记录 mtime，供 file_edit 做修改检测
        if let Ok(meta) = tokio::fs::metadata(&path).await
            && let Ok(mtime) = meta.modified() {
                ctx.file_tracker.touch(&ctx.chat_room_id, path.clone(), mtime);
            }
        ToolResult::ok(out)
    }
}

// ─── FileWrite ─────────────────────────────────────────────────

pub struct FileWrite;

#[derive(Deserialize, JsonSchema)]
struct FileWriteArgs {
    /// File path (relative to working dir, or absolute)
    path: String,
    /// Content to write
    content: String,
}

#[async_trait]
impl Tool for FileWrite {
    fn name(&self) -> &str { "file_write" }
    fn description(&self) -> &str { "Write content to a file (creates or overwrites)" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<FileWriteArgs>() }
    fn prompt(&self) -> &str {
        "Write content to a file (creates or overwrites).\n\
         **When to use**: Creating new files or doing a full rewrite.\n\
         **Tips**:\n\
         - Creates parent directories automatically.\n\
         - **Overwrites** existing files — for partial edits, prefer `file_edit`.\n\
         - For large files with small changes, use `file_edit` instead."
    }
    fn category(&self) -> ToolCategory { ToolCategory::Filesystem }
    // is_read_only 用分类默认 false（写操作）
    fn path_target(&self, args: &serde_json::Value) -> Option<PathBuf> { extract_path(args) }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: FileWriteArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let path = resolve_path(&args.path, &ctx.working_dir);
        if let Some(parent) = path.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await {
                return ToolResult::error(format!("Failed to create dirs: {}", e));
            }
        match tokio::fs::write(&path, &args.content).await {
            Ok(()) => {
                // 记录 mtime（agent 刚写了完整内容，知道当前状态）
                if let Ok(meta) = tokio::fs::metadata(&path).await
                    && let Ok(mtime) = meta.modified() {
                        ctx.file_tracker.touch(&ctx.chat_room_id, path.clone(), mtime);
                    }
                ToolResult::ok(format!("Written {} bytes to {}", args.content.len(), path.display()))
            }
            Err(e) => ToolResult::error(format!("Failed to write {}: {}", path.display(), e)),
        }
    }
}

// ─── FileEdit ──────────────────────────────────────────────────

pub struct FileEdit;

#[derive(Deserialize, JsonSchema)]
struct FileEditArgs {
    /// File path (relative to working dir, or absolute)
    path: String,
    /// Text to find (must match uniquely unless replace_all)
    old_text: String,
    /// Replacement text
    new_text: String,
    /// Replace all occurrences (default false)
    #[serde(default)]
    replace_all: bool,
}

#[async_trait]
impl Tool for FileEdit {
    fn name(&self) -> &str { "file_edit" }
    fn description(&self) -> &str { "Replace text in a file (exact string match)" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<FileEditArgs>() }
    fn prompt(&self) -> &str {
        "Replace exact text in a file.\n\
         **When to use**: Modifying part of an existing file (preferred over `file_write`).\n\
         **Tips**:\n\
         - `old_text` must match **exactly** (whitespace/indentation/newlines).\n\
         - Read the file first to copy exact text as `old_text`.\n\
         - Unless `replace_all: true`, `old_text` must match **uniquely** — if it appears\n\
           multiple times, the call fails; provide longer context to disambiguate.\n\
         - Use `replace_all: true` to rename an identifier across a file."
    }
    fn category(&self) -> ToolCategory { ToolCategory::Filesystem }
    fn path_target(&self, args: &serde_json::Value) -> Option<PathBuf> { extract_path(args) }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: FileEditArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let path = resolve_path(&args.path, &ctx.working_dir);

        // 修改检测：文件自上次读取后被外部改过 → 拒绝，要求重新读
        //（文件不存在 → 后续 read_to_string 会报错；平台不支持 mtime → 跳过检测）
        if let Ok(meta) = tokio::fs::metadata(&path).await
            && let Ok(mtime) = meta.modified()
            && let Err(msg) = ctx.file_tracker.verify(&ctx.chat_room_id, &path, mtime)
        {
            return ToolResult::error(format!("{}: {}", path.display(), msg));
        }

        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            Err(e) => return ToolResult::error(format!("Failed to read {}: {}", path.display(), e)),
        };

        // 空 old_text 校验：空串会匹配每个字符边界，replace 会把 new_text 插满字符之间毁掉文件
        if args.old_text.trim().is_empty() {
            return ToolResult::error("old_text must not be empty.");
        }

        // CRLF 兼容：file_read 输出的行是 LF（剥离 \r），但文件内容可能是 CRLF（Windows）。
        // 检测到 CRLF 时，把 old_text/new_text 的 \n 转成 \r\n 再匹配/替换，写回保持原格式。
        let crlf = content.contains("\r\n");
        let old = if crlf { args.old_text.replace('\n', "\r\n") } else { args.old_text.clone() };
        let new = if crlf { args.new_text.replace('\n', "\r\n") } else { args.new_text.clone() };

        let count = content.matches(&old).count();
        if count == 0 {
            return ToolResult::error(format!(
                "old_text not found in {}. Make sure the text matches exactly.",
                path.display()
            ));
        }
        // 唯一性校验：非 replace_all 时多处匹配拒绝执行（避免改错位置）
        if !args.replace_all && count > 1 {
            return ToolResult::error(format!(
                "old_text matches {} places in {}. Provide more context to match uniquely, or set replace_all: true.",
                count, path.display()
            ));
        }

        let new_content = if args.replace_all {
            content.replace(&old, &new)
        } else {
            content.replacen(&old, &new, 1)
        };

        match tokio::fs::write(&path, &new_content).await {
            Ok(()) => {
                // 编辑改变了文件 → 更新 tracker（新 mtime）
                if let Ok(meta) = tokio::fs::metadata(&path).await
                    && let Ok(mtime) = meta.modified() {
                        ctx.file_tracker.touch(&ctx.chat_room_id, path.clone(), mtime);
                    }
                let diff = compute_diff(&args.old_text, &args.new_text);
                ToolResult::ok(format!("Replaced {} occurrence(s) in {}:\n{}", count, path.display(), diff))
            }
            Err(e) => ToolResult::error(format!("Failed to write {}: {}", path.display(), e)),
        }
    }
}

/// 图片读取上限。按 base64 后 payload 算（Anthropic 的 5MB 限制指请求载荷，
/// 原始字节 ×4/3 膨胀，3.75MB 原始字节 ≈ 5MB base64，三协议都安全）；
/// 压缩/缩放是第二刀
const MAX_IMAGE_BYTES: u64 = 3_932_160; // 3.75 MB

/// 读图片文件：大小检查 + 摘要文字 + 图片路径（协议层组装成 Image 块发给多模态模型）
async fn read_image(path: &Path) -> ToolResult {
    let meta = match tokio::fs::metadata(path).await {
        Ok(m) => m,
        Err(e) => return ToolResult::error(format!("Failed to read {}: {}", path.display(), e)),
    };
    if meta.len() > MAX_IMAGE_BYTES {
        return ToolResult::error(format!(
            "{} is {:.1} MB, exceeds the 5 MB image limit; resize or compress it first",
            path.display(),
            meta.len() as f64 / 1024.0 / 1024.0
        ));
    }
    ToolResult::ok_with_images(
        format!("(image: {}, {:.1} KB)", path.display(), meta.len() as f64 / 1024.0),
        vec![path.to_string_lossy().into_owned()],
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_image_small_ok_and_oversize_error() {
        // 小图：摘要文字 + 图片路径
        let path = std::env::temp_dir().join("wem_test_read_img.png");
        std::fs::write(&path, b"fake-png-bytes").unwrap();
        let r = read_image(&path).await;
        assert!(!r.is_error);
        assert!(r.content.contains("(image:"));
        assert_eq!(r.images, vec![path.to_string_lossy().into_owned()]);

        // 超限（>3.75MB 原始字节，base64 后超 Anthropic 5MB 载荷限）：报错不返图
        let big = std::env::temp_dir().join("wem_test_read_big.png");
        std::fs::write(&big, vec![0u8; 4 * 1024 * 1024]).unwrap();
        let r = read_image(&big).await;
        assert!(r.is_error);
        assert!(r.content.contains("image limit"));
        std::fs::remove_file(&big).ok();
    }
}
