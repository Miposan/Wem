//! FileOps — 文件系统工具
//!
//! 两个工具走 register_fs：path_targets 供权限引擎做危险路径检查 + 路径规则
//! 匹配（判定与执行共用 extract_path + resolve_path，读同一条路径）。
//! 所有路径相对 working_dir 解析。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{FsTool, Tool, ToolContext, ToolResult, schema_for, parse_tool_args};
use wem_protocol::message::ContentBlock;

/// 相对路径解析到 working_dir，绝对路径原样返回
pub fn resolve_path(path: &str, working_dir: &Path) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() { p.to_path_buf() } else { working_dir.join(p) }
}

/// 从 args 提取 path 字段（权限检查在 execute 前，避免完整反序列化）
fn extract_path(args: &serde_json::Value) -> Option<String> {
    args.get("path").and_then(|v| v.as_str()).map(String::from)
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
         - Output format: `<line_no>\\t<content>` (1-based). Reference line numbers when using apply_patch.\n\
         - Image files (png/jpg/jpeg/gif/webp) are returned as images (max 3.75 MB),\n\
           viewable by multimodal models; offset/limit do not apply to them.\n\
         - Always read before editing to ensure accurate changes."
    }

    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("?");
        if result.is_error() {
            return format!("读取 {path} 失败");
        }
        if result.images.is_empty() {
            format!("读取 {}（{} 行）", path, result.content.lines().count())
        } else {
            format!("读取图片 {path}")
        }
    }

    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: FileReadArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let path = resolve_path(&args.path, &ctx.env.working_dir);
        // 图片文件走多模态通道：不读文本（会 invalid utf-8 报错），返回摘要 + 图片块，
        // 多模态模型直接看图、纯文本模型至少拿到文件信息
        if ContentBlock::image_media_type(&path.to_string_lossy()).is_some() {
            return read_image(&path).await;
        }
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            Err(e) => return ToolResult::soft_error(format!("Failed to read {}: {}", path.display(), e)),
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
        // 记录 mtime，供 apply_patch 做修改检测
        if let Ok(meta) = tokio::fs::metadata(&path).await
            && let Ok(mtime) = meta.modified() {
                ctx.resources.file_tracker.touch(&ctx.ident.session_id, path.clone(), mtime);
            }
        ToolResult::ok(out)
    }
}

impl FsTool for FileRead {
    fn path_targets(&self, args: &serde_json::Value, working_dir: &Path) -> Vec<PathBuf> {
        extract_path(args)
            .map(|p| vec![resolve_path(&p, working_dir)])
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
    fn name(&self) -> &str { "file_write" }
    fn description(&self) -> &str { "Write content to a file (creates or overwrites)" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<FileWriteArgs>() }
    fn prompt(&self) -> &str {
        "Write content to a file (creates or overwrites).\n\
         **When to use**: Creating new files or doing a full rewrite.\n\
         **Tips**:\n\
         - Creates parent directories automatically.\n\
         - **Overwrites** existing files — for partial edits, prefer `apply_patch`.\n\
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
        if let Some(parent) = path.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await {
                return ToolResult::soft_error(format!("Failed to create dirs: {}", e));
            }
        match tokio::fs::write(&path, &args.content).await {
            Ok(()) => {
                // 记录 mtime（agent 刚写了完整内容，知道当前状态）
                if let Ok(meta) = tokio::fs::metadata(&path).await
                    && let Ok(mtime) = meta.modified() {
                        ctx.resources.file_tracker.touch(&ctx.ident.session_id, path.clone(), mtime);
                    }
                ToolResult::ok(format!("Written {} bytes to {}", args.content.len(), path.display()))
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

/// 图片读取上限。按 base64 后 payload 算（Anthropic 的 5MB 限制指请求载荷，
/// 原始字节 ×4/3 膨胀，3.75MB 原始字节 ≈ 5MB base64，三协议都安全）；
/// 压缩/缩放是第二刀
const MAX_IMAGE_BYTES: u64 = 3_932_160; // 3.75 MB

/// 读图片文件：大小检查 + 摘要文字 + 图片路径（协议层组装成 Image 块发给多模态模型）
async fn read_image(path: &Path) -> ToolResult {
    let meta = match tokio::fs::metadata(path).await {
        Ok(m) => m,
        Err(e) => return ToolResult::soft_error(format!("Failed to read {}: {}", path.display(), e)),
    };
    if meta.len() > MAX_IMAGE_BYTES {
        return ToolResult::soft_error(format!(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_image_small_ok_and_oversize_error() {
        // 小图：摘要文字 + 图片路径
        let path = std::env::temp_dir().join("wem_test_read_img.png");
        std::fs::write(&path, b"fake-png-bytes").unwrap();
        let r = read_image(&path).await;
        assert!(!r.is_error());
        assert!(r.content.contains("(image:"));
        assert_eq!(r.images, vec![path.to_string_lossy().into_owned()]);

        // 超限（>3.75MB 原始字节，base64 后超 Anthropic 5MB 载荷限）：报错不返图
        let big = std::env::temp_dir().join("wem_test_read_big.png");
        std::fs::write(&big, vec![0u8; 4 * 1024 * 1024]).unwrap();
        let r = read_image(&big).await;
        assert!(r.is_error());
        assert!(r.content.contains("image limit"));
        std::fs::remove_file(&big).ok();
    }
}
