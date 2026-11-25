//! write_file — 整文件覆盖；走与 apply_patch 同一套编辑守卫。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::paths::{extract_path, resolve_path};
use crate::agent::tools::{FsTool, Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

pub(crate) fn register(reg: &crate::agent::tools::layer::registry::ToolRegistry) {
    reg.register_fs(FileWrite);
}

// ─── FileWrite ─────────────────────────────────────────────────

pub(crate) struct FileWrite;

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
        if let Err(msg) = crate::agent::tools::edit_guard::verify_before_edit(ctx, &path).await {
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
                crate::agent::tools::edit_guard::touch_after_edit(ctx, &path).await;
                // 覆盖写回带 diff（模型自查改了什么，与 apply_patch 同款回显）
                let body = match &original {
                    Some(old) if old != &args.content => format!(
                        "Written {} bytes to {}:\n{}",
                        args.content.len(),
                        path.display(),
                        crate::agent::tools::edit_guard::compute_diff(old, &args.content),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// write_file 守卫：未读过的既有文件被拒；读过（touch）后放行且回带 diff；
    /// 新建文件直接放行
    #[tokio::test]
    async fn write_guard_requires_read_and_returns_diff() {
        let dir = std::env::temp_dir().join(format!("wem_write_guard_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("a.txt");
        std::fs::write(&target, "old\n").unwrap();

        let ctx = crate::agent::tools::test_support::test_ctx(&dir);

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
        let hash =
            crate::agent::tools::file_tracker::content_hash(&std::fs::read(&target).unwrap());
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
}
