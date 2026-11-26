//! read_file 工具本体：声明、分页与超长行策略、Tool 与 FsTool 实现、注册入口。

//! read_file — 按行号视图读文件；图片走多模态通道。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::paths::resolve_path;
use crate::agent::tools::result::is_session_artifact;
use crate::agent::tools::{FsTool, Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// read_file 缺省分页上限（不显式传 limit 时的最大行数）。4000 行让常见源文件
/// 一趟读完，省一次续读往返；再大就超出「一次看清一个文件」的用途，且单次结果
/// 的大小防线在单行截断（MAX_LINE_CHARS）与组装出口的 tool_result 字节上限
pub(super) const DEFAULT_MAX_LINES: usize = 4000;
/// 单行显示上限（超长行截断——压缩产物一行几 MB）
pub(super) const MAX_LINE_CHARS: usize = 2000;
/// 单次调用最多读几个文件：多文件一次取省掉每轮一次完整请求；再多是手滑
const MAX_FILES_PER_READ: usize = 10;

use super::lines::read_one;

pub(crate) fn register(reg: &crate::agent::tools::registry::ToolRegistry) {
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
    /// Start line (1-based, default 1). For a path under this session's tool-artifact
    /// dir (spilled tool output) offset counts characters instead of lines
    #[serde(default)]
    offset: Option<usize>,
    /// Max lines to read (default 4000). For a tool artifact: max characters
    /// (default 8000, never more than one tool result may carry)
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
         - A path under this session's tool-artifact dir (spilled tool output) is read by \
         character range instead of lines: `offset`/`limit` count characters, and the result \
         says which range you got plus the offset to continue from.\n\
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
        // 全部来源都是本会话的落盘产物时，这段正文已经是 artifact 的一份副本，
        // 执行器不会再落盘（见 ToolResult::from_artifact）
        let mut from_artifact = true;
        for entry in &args.files {
            let path = resolve_path(&entry.path, &ctx.env.working_dir);
            from_artifact &= is_session_artifact(&ctx.ident.session_id, &path);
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
        let mut result = if images.is_empty() {
            ToolResult::ok(out)
        } else {
            ToolResult::ok_with_images(out, images)
        };
        result.from_artifact = from_artifact;
        result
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
    use crate::agent::tools::test_support;

    /// 落盘产物读回来要标成「已经是落盘内容」（执行器据此不再落盘），普通文件
    /// 不标；一个调用里混着普通文件时也不算——那段正文不是某份落盘内容的副本
    #[tokio::test]
    async fn reading_a_session_artifact_is_marked_and_a_plain_file_is_not() {
        let dir = std::env::temp_dir().join(format!("wem_read_artifact_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plain.txt"), "hello\n").unwrap();
        let ctx = test_support::test_ctx(&dir);
        // 与生产同一条路落一份 artifact：路径落在本会话的 session_dir/tools 下
        let mut spilled = ToolResult::ok("x".repeat(100));
        spilled.spill(&ctx.ident.session_id).await;
        let artifact_path = spilled.artifact.expect("应落盘").path;

        let read = |paths: Vec<&str>| {
            let files: Vec<serde_json::Value> = paths
                .into_iter()
                .map(|path| serde_json::json!({ "path": path }))
                .collect();
            serde_json::json!({ "files": files })
        };
        let artifact_only = FileRead.execute(read(vec![&artifact_path]), &ctx).await;
        let plain_only = FileRead.execute(read(vec!["plain.txt"]), &ctx).await;
        let mixed = FileRead
            .execute(read(vec![&artifact_path, "plain.txt"]), &ctx)
            .await;

        assert!(
            !artifact_only.is_error(),
            "artifact 应能读回：{}",
            artifact_only.content
        );
        assert!(
            artifact_only.from_artifact,
            "读 artifact 的结果不再二次落盘"
        );
        assert!(!plain_only.from_artifact, "普通文件照常走在落盘阈值上");
        assert!(
            !mixed.from_artifact,
            "混着普通文件时，这段正文不是某份落盘内容的副本"
        );

        let _ = tokio::fs::remove_dir_all(wem_protocol::paths::session_dir(&ctx.ident.session_id))
            .await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 缺省分页：一趟读满 DEFAULT_MAX_LINES 行，并写明续读方式（超限不静默截断）
    #[tokio::test]
    async fn default_paging_reads_one_batch_and_tells_how_to_continue() {
        let dir = std::env::temp_dir().join(format!("wem_read_page_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let total = DEFAULT_MAX_LINES + 10;
        let body: String = (1..=total).map(|line| format!("line {line}\n")).collect();
        std::fs::write(dir.join("big.txt"), body).unwrap();

        let ctx = test_support::test_ctx(&dir);
        let result = FileRead
            .execute(serde_json::json!({"files": [{"path": "big.txt"}]}), &ctx)
            .await;

        assert!(
            result.content.starts_with("   1\tline 1\n"),
            "{}",
            result.content
        );
        assert!(
            result.content.contains(&format!(
                "(showing lines 1-{DEFAULT_MAX_LINES} of {total}; use offset={} to continue)",
                DEFAULT_MAX_LINES + 1
            )),
            "{}",
            result.content
        );
        assert_eq!(result.content.lines().count(), DEFAULT_MAX_LINES + 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 二进制落盘产物（save_binary 的图片）与文本产物同住一个目录：图片仍走图片
    /// 通道，不能被按字符范围当正文读成一坨乱码
    #[tokio::test]
    async fn binary_artifact_still_goes_through_the_image_channel() {
        let mut ctx = test_support::test_ctx(&std::env::temp_dir());
        ctx.ident.session_id = format!("artifact-image-{}", uuid::Uuid::new_v4().simple());
        let dir = wem_protocol::paths::session_dir(&ctx.ident.session_id).join("tools");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        std::fs::write(&path, b"fake-png-bytes").unwrap();

        let result = FileRead
            .execute(
                serde_json::json!({"files": [{"path": path.to_string_lossy()}]}),
                &ctx,
            )
            .await;

        assert_eq!(
            result.images,
            vec![path.to_string_lossy().into_owned()],
            "{}",
            result.content
        );
        let _ = std::fs::remove_dir_all(wem_protocol::paths::session_dir(&ctx.ident.session_id));
    }
}
