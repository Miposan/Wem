//! read_file 工具本体：声明、分页与超长行策略、Tool 与 FsTool 实现、注册入口。

//! read_file — 按行号视图读文件；图片走多模态通道。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::paths::resolve_path;
use crate::agent::tools::{FsTool, Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// read_file 缺省分页上限（不显式传 limit 时的最大行数；对齐 Claude Code 的 2000）
pub(super) const DEFAULT_MAX_LINES: usize = 2000;
/// 单行显示上限（超长行截断——压缩产物一行几 MB）
pub(super) const MAX_LINE_CHARS: usize = 2000;
/// 单次调用最多读几个文件：多文件一次取省掉每轮一次完整请求；再多是手滑
const MAX_FILES_PER_READ: usize = 10;

use super::lines::read_one;

pub(crate) fn register(reg: &crate::agent::tools::layer::registry::ToolRegistry) {
    reg.register_fs(FileRead);
}

pub(crate) struct FileRead;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_read_is_exempt_from_spill() {
        assert_eq!(FileRead.result_spill_limit_chars(), None);
    }
}
