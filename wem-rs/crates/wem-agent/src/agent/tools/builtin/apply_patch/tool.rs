//! apply_patch 工具本体：声明、Tool 与 FsTool 实现、注册入口。
//!
//! 两个实现共用同一次 parse_patch——权限引擎看到的路径就是执行写到的路径。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::layer::{
    FsTool, Tool, ToolContext, ToolResult, parse_tool_args, schema_for,
};
use crate::agent::tools::shared::paths::resolve_path;

use super::exec::execute_patch;
use super::patch::{FileOp, parse_patch};

/// harness 限制：单个 patch 最大文件数（超过直接拒绝，提示拆包）
const MAX_FILES_PER_PATCH: usize = 20;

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
}
