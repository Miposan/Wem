//! FileOps — 文件系统工具
//!
//! 两个工具走 register_fs：path_targets 供权限引擎做危险路径检查 + 路径规则
//! 匹配（判定与执行共用 extract_path + resolve_path，读同一条路径）。
//! 所有路径相对 working_dir 解析。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{FsTool, Tool, ToolContext, ToolResult, parse_tool_args, schema_for};
use wem_protocol::agent::message::ContentBlock;

/// read_file 缺省分页上限（不显式传 limit 时的最大行数；对齐 Claude Code 的 2000）
const DEFAULT_MAX_LINES: usize = 2000;
/// 单行显示上限（超长行截断——压缩产物一行几 MB）
const MAX_LINE_CHARS: usize = 2000;
/// 单次调用最多读几个文件：多文件一次取省掉每轮一次完整请求；再多是手滑
const MAX_FILES_PER_READ: usize = 10;

/// 相对路径解析到 working_dir，绝对路径原样返回
pub fn resolve_path(path: &str, working_dir: &Path) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        working_dir.join(p)
    }
}

/// 从 args 提取 path 字段（权限检查在 execute 前，避免完整反序列化）
fn extract_path(args: &serde_json::Value) -> Option<String> {
    args.get("path").and_then(|v| v.as_str()).map(String::from)
}

// ─── FileRead ──────────────────────────────────────────────────

pub struct FileRead;

#[derive(Deserialize, JsonSchema)]
struct FileReadArgs {
    /// Files to read (1..=10). Several files = one call, not several calls
    files: Vec<FileReadEntry>,
}

#[derive(Deserialize, JsonSchema)]
struct FileReadEntry {
    /// File path (absolute or relative to working dir)
    path: String,
    /// Start line (1-based, default 1)
    #[serde(default)]
    offset: Option<usize>,
    /// Max lines to read (default 2000)
    #[serde(default)]
    limit: Option<usize>,
}

#[async_trait]
impl Tool for FileRead {
    fn name(&self) -> &str {
        "read_file"
    }
    fn description(&self) -> &str {
        "Read file content with line numbers"
    }
    fn input_schema(&self) -> serde_json::Value {
        schema_for::<FileReadArgs>()
    }
    fn prompt(&self) -> &str {
        "Read file content from disk, returned with line numbers.\n\
         **When to use**: Inspect file content before editing, or answer questions about files.\n\
         **Tips**:\n\
         - `files` is an array (1..=10 entries): read several files in ONE call, not one call \
         per file. Each entry: `path` plus optional `offset` / `limit`.\n\
         - Paths are relative to the working dir, or absolute.\n\
         - Use `offset` and `limit` to read specific line ranges for large files.\n\
         - Output format: `<line_no>\\t<content>` (1-based). Reference line numbers when using apply_patch.\n\
         - Image files (png/jpg/jpeg/gif/webp) are returned as images (oversized ones\n\
           are auto-downscaled at projection; hard gate 50 MB), viewable by multimodal\n\
           models; offset/limit do not apply to them.\n\
         - Always read before editing to ensure accurate changes."
    }

    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let files: Vec<&str> = args
            .get("files")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|entry| entry.get("path").and_then(|v| v.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        let head = files.first().copied().unwrap_or("?");
        if result.is_error() {
            return match files.len() {
                0 | 1 => format!("读取 {head} 失败"),
                n => format!("读取 {n} 个文件失败"),
            };
        }
        let lines = result.content.lines().count();
        if result.images.is_empty() {
            match files.len() {
                0 | 1 => format!("读取 {head}（{lines} 行）"),
                n => format!("读取 {head} 等 {n} 个文件（{lines} 行）"),
            }
        } else {
            match files.len() {
                0 | 1 => format!("读取图片 {head}"),
                n => format!("读取 {n} 个文件（含图片）"),
            }
        }
    }

    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool {
        true
    }

    fn result_spill_limit_chars(&self) -> Option<usize> {
        // 读取落盘结果不能再触发一次落盘，否则模型会在 artifact 之间循环。
        None
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: FileReadArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        if args.files.is_empty() {
            return ToolResult::error("Invalid args: files is empty (give 1..=10 entries)");
        }
        if args.files.len() > MAX_FILES_PER_READ {
            return ToolResult::error(format!(
                "Too many files in one call ({}), max {MAX_FILES_PER_READ}",
                args.files.len()
            ));
        }
        let batch = args.files.len() > 1;

        let mut out = String::new();
        let mut images: Vec<String> = Vec::new();
        let mut failures = 0usize;
        for entry in &args.files {
            let path = resolve_path(&entry.path, &ctx.env.working_dir);
            // 多文件时每段打头写路径：否则读回几段正文分不清谁是谁
            if batch {
                out.push_str(&format!("=== {} ===\n", entry.path));
            }
            match read_one(ctx, &path, entry.offset, entry.limit).await {
                Ok(mut section) => {
                    out.push_str(&section.text);
                    images.append(&mut section.images);
                }
                Err(message) => {
                    // 逐文件失败不拖垮整批：其余文件照常读（与 apply_patch 同一纪律）
                    failures += 1;
                    out.push_str(&message);
                    out.push('\n');
                }
            }
        }
        if failures == args.files.len() {
            return ToolResult::soft_error(out.trim_end().to_string());
        }
        if images.is_empty() {
            ToolResult::ok(out)
        } else {
            ToolResult::ok_with_images(out, images)
        }
    }
}

/// 单个文件的读取产出（多文件批量时逐段拼接）
struct FileSection {
    text: String,
    images: Vec<String>,
}

/// 读一个文件：文本按行号视图分页，图片走多模态通道
async fn read_one(
    ctx: &ToolContext,
    path: &Path,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<FileSection, String> {
    // 图片文件走多模态通道：不读文本（会 invalid utf-8 报错），返回摘要 + 图片块，
    // 多模态模型直接看图、纯文本模型至少拿到文件信息
    if ContentBlock::image_media_type(&path.to_string_lossy()).is_some() {
        let result = read_image(ctx, path).await;
        if result.is_error() {
            return Err(result.content);
        }
        return Ok(FileSection {
            text: result.content,
            images: result.images,
        });
    }
    let content = tokio::fs::read_to_string(path)
        .await
        .map_err(|e| format!("Failed to read {}: {}", path.display(), e))?;
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len();
    let start = offset.unwrap_or(1).saturating_sub(1); // 1-based → 0-based
    // 缺省分页上限：不显式传 limit 时最多读 DEFAULT_MAX_LINES 行——
    // 大文件默认全读会把上下文一次烧光（模型被迫重读时又有续读提示）
    let end = limit
        .map(|l| (start + l).min(total))
        .unwrap_or_else(|| (start + DEFAULT_MAX_LINES).min(total));
    if start >= total {
        return Ok(FileSection {
            text: format!("(empty range: file has {total} lines)\n"),
            images: Vec::new(),
        });
    }
    // 行号格式：4 位右对齐 + tab + 内容（真实行号，从 start+1 起）；
    // 超长单行截断（压缩产物一行几 MB）
    let mut out = String::new();
    for (i, line) in lines[start..end].iter().enumerate() {
        let shown: std::borrow::Cow<'_, str> = if line.chars().count() > MAX_LINE_CHARS {
            let cut = line
                .char_indices()
                .nth(MAX_LINE_CHARS)
                .map(|(idx, _)| idx)
                .unwrap_or(line.len());
            format!(
                "{}... [line truncated at {MAX_LINE_CHARS} chars]",
                &line[..cut]
            )
            .into()
        } else {
            (*line).into()
        };
        out.push_str(&format!("{:>4}\t{}\n", start + i + 1, shown));
    }
    // 没读到头写明续读方式（模型不必凭猜补读）
    if end < total {
        out.push_str(&format!(
            "(showing lines {}-{} of {}; use offset={} to continue)\n",
            start + 1,
            end,
            total,
            end + 1
        ));
    }
    // 记录 mtime + 内容指纹，供 apply_patch 做修改检测（指纹用读到的
    // 真实内容算，不是格式化后的行号视图——续读页也算「读过此文件」，
    // 后续校验比对的是整份文件）
    if let Ok(meta) = tokio::fs::metadata(path).await {
        ctx.resources.file_tracker.touch(
            &ctx.ident.agent_id,
            path,
            &ctx.env.working_dir,
            meta.len(),
            super::file_tracker::content_hash(content.as_bytes()),
        );
    }
    Ok(FileSection {
        text: out,
        images: Vec::new(),
    })
}

impl FsTool for FileRead {
    fn path_targets(&self, args: &serde_json::Value, working_dir: &Path) -> Vec<PathBuf> {
        // 权限引擎要对整批路径做危险路径检查 + 规则匹配（一个都不能漏）
        args.get("files")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|entry| entry.get("path").and_then(|v| v.as_str()))
                    .map(|p| resolve_path(p, working_dir))
                    .collect()
            })
            .unwrap_or_default()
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
    fn name(&self) -> &str {
        "write_file"
    }
    fn description(&self) -> &str {
        "Write content to a file (creates or overwrites)"
    }
    fn input_schema(&self) -> serde_json::Value {
        schema_for::<FileWriteArgs>()
    }
    fn prompt(&self) -> &str {
        "Write content to a file (creates or overwrites).\n\
         **When to use**: Creating new files or doing a full rewrite.\n\
         **Tips**:\n\
         - Creates parent directories automatically.\n\
         - **Overwrites** existing files — for partial edits, prefer `apply_patch`.\n\
         - Overwriting an existing file requires reading it first (read_file); \
           the same read-before-write guard as apply_patch applies.\n\
         - For large files with small changes, use `apply_patch` instead."
    }

    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("?");
        if result.is_error() {
            format!("写入 {path} 失败")
        } else {
            format!("写入 {path}")
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: FileWriteArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let path = resolve_path(&args.path, &ctx.env.working_dir);

        // 编辑守卫（与 apply_patch 共用同一套）：既有文件须本会话读过且未被外部改动
        if let Err(msg) = super::edit_guard::verify_before_edit(ctx, &path).await {
            return ToolResult::error(msg);
        }
        // 落盘前存快照（撤销的数据层；本轮首编辑开点、同文件一次）
        (ctx.resources.snapshot)(&path);
        // 原文读出供 diff 回显；读不到 = 新建文件，无 diff
        let original = tokio::fs::read_to_string(&path).await.ok();

        if let Some(parent) = path.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            return ToolResult::soft_error(format!("Failed to create dirs: {}", e));
        }
        match tokio::fs::write(&path, &args.content).await {
            Ok(()) => {
                super::edit_guard::touch_after_edit(ctx, &path).await;
                // 覆盖写回带 diff（模型自查改了什么，与 apply_patch 同款回显）
                let body = match &original {
                    Some(old) if old != &args.content => format!(
                        "Written {} bytes to {}:\n{}",
                        args.content.len(),
                        path.display(),
                        super::edit_guard::compute_diff(old, &args.content),
                    ),
                    Some(_) => format!(
                        "Written {} bytes to {} (content unchanged)",
                        args.content.len(),
                        path.display()
                    ),
                    None => format!(
                        "Written {} bytes to {} (new file)",
                        args.content.len(),
                        path.display()
                    ),
                };
                ToolResult::ok(body)
            }
            Err(e) => ToolResult::soft_error(format!("Failed to write {}: {}", path.display(), e)),
        }
    }
}

impl FsTool for FileWrite {
    fn path_targets(&self, args: &serde_json::Value, working_dir: &Path) -> Vec<PathBuf> {
        extract_path(args)
            .map(|p| vec![resolve_path(&p, working_dir)])
            .unwrap_or_default()
    }
}

/// 图片读取上限（宽）：请求载荷内的缩放由投影层统一兜底（超载图自动
/// 重编码 PNG，见 provider/types.rs），这里只挡手滑读巨型文件
const MAX_IMAGE_BYTES: u64 = 52_428_800; // 50 MB

/// 读图片文件：大小闸门 + 摘要文字 + 图片路径（投影层组装成 Image 块
/// 发给多模态模型；超载荷图在投影时缩放）。
/// 读出内容同样记入 file_tracker——图片与文本走同一守卫协议：不记指纹的话
/// 「先 read_file 再写」对图片永远无法满足（读了不 touch，写入永远被拒）
async fn read_image(ctx: &ToolContext, path: &Path) -> ToolResult {
    let meta = match tokio::fs::metadata(path).await {
        Ok(m) => m,
        Err(e) => {
            return ToolResult::soft_error(format!("Failed to read {}: {}", path.display(), e));
        }
    };
    if meta.len() > MAX_IMAGE_BYTES {
        return ToolResult::soft_error(format!(
            "{} is {:.1} MB, too large for an image input (50 MB limit)",
            path.display(),
            meta.len() as f64 / 1024.0 / 1024.0
        ));
    }
    let bytes = match tokio::fs::read(path).await {
        Ok(b) => b,
        Err(e) => {
            return ToolResult::soft_error(format!("Failed to read {}: {}", path.display(), e));
        }
    };
    ctx.resources.file_tracker.touch(
        &ctx.ident.agent_id,
        path,
        &ctx.env.working_dir,
        bytes.len() as u64,
        super::file_tracker::content_hash(&bytes),
    );
    ToolResult::ok_with_images(
        format!(
            "(image: {}, {:.1} KB)",
            path.display(),
            bytes.len() as f64 / 1024.0
        ),
        vec![path.to_string_lossy().into_owned()],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_read_is_exempt_from_spill() {
        assert_eq!(FileRead.result_spill_limit_chars(), None);
    }

    /// write_file 守卫：未读过的既有文件被拒；读过（touch）后放行且回带 diff；
    /// 新建文件直接放行
    #[tokio::test]
    async fn write_guard_requires_read_and_returns_diff() {
        let dir = std::env::temp_dir().join(format!("wem_write_guard_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("a.txt");
        std::fs::write(&target, "old\n").unwrap();

        let ctx = super::super::test_support::test_ctx(&dir);

        // 未读过：拒绝，提示先读
        let r = FileWrite
            .execute(
                serde_json::json!({"path": "a.txt", "content": "new\n"}),
                &ctx,
            )
            .await;
        assert!(r.is_error(), "未读过应拒绝");
        assert!(r.content.contains("has not been read"), "{}", r.content);

        // 标记读过 → 覆盖成功且回带 diff
        let meta = std::fs::metadata(&target).unwrap();
        let hash = super::super::file_tracker::content_hash(&std::fs::read(&target).unwrap());
        ctx.resources
            .file_tracker
            .touch("main", &target, &ctx.env.working_dir, meta.len(), hash);
        let r = FileWrite
            .execute(
                serde_json::json!({"path": "a.txt", "content": "new\n"}),
                &ctx,
            )
            .await;
        assert!(!r.is_error(), "读过应放行: {}", r.content);
        assert!(r.content.contains("+1 −1"), "回带 diff: {}", r.content);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new\n");

        // 新建文件：无需先读，直接放行
        let r = FileWrite
            .execute(serde_json::json!({"path": "b.txt", "content": "x"}), &ctx)
            .await;
        assert!(!r.is_error());
        assert!(r.content.contains("new file"), "{}", r.content);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn read_image_small_ok_and_large_passes_to_projection() {
        let ctx = super::super::test_support::test_ctx(&std::env::temp_dir());
        // 小图：摘要文字 + 图片路径
        let path = std::env::temp_dir().join("wem_test_read_img.png");
        std::fs::write(&path, b"fake-png-bytes").unwrap();
        let r = read_image(&ctx, &path).await;
        assert!(!r.is_error());
        assert!(r.content.contains("(image:"));
        assert_eq!(r.images, vec![path.to_string_lossy().into_owned()]);
        // 读图片同样记指纹：守卫的「先读后写」对图片文件也成立
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            ctx.resources
                .file_tracker
                .verify(
                    "main",
                    &path,
                    &ctx.env.working_dir,
                    bytes.len() as u64,
                    super::super::file_tracker::content_hash(&bytes)
                )
                .is_ok(),
            "读图片后应能通过编辑守卫"
        );

        // 4MB 级的大图：不再在读取层报错——超载荷的缩放由投影层兜底
        //（provider/types.rs 的 read_image_data）
        let big = std::env::temp_dir().join("wem_test_read_big.png");
        std::fs::write(&big, vec![0u8; 4 * 1024 * 1024]).unwrap();
        let r = read_image(&ctx, &big).await;
        assert!(!r.is_error(), "{}", r.content);
        assert_eq!(r.images.len(), 1);
        std::fs::remove_file(&big).ok();
    }
}
