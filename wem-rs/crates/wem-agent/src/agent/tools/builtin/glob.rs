//! glob — 按文件名或路径模式找文件（gitignore 感知）。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// Glob 结果上限
const MAX_GLOB_RESULTS: usize = 200;

pub(crate) struct Glob;

#[derive(Deserialize, JsonSchema)]
struct GlobArgs {
    /// Glob 模式，如 **/*.rs、src/**/*.ts、**/test_*.py
    pattern: String,
    /// 限定子目录（相对 working dir），可选
    #[serde(default)]
    path: Option<String>,
}

#[async_trait]
impl Tool for Glob {
    fn aliases(&self) -> &'static [&'static str] {
        &["find", "findfiles", "globsearch", "list"]
    }

    fn name(&self) -> &str {
        "glob"
    }
    fn description(&self) -> &str {
        "Find files by name/path pattern (gitignore-aware)"
    }
    fn input_schema(&self) -> serde_json::Value {
        schema_for::<GlobArgs>()
    }
    fn prompt(&self) -> &str {
        "Find files matching a glob pattern.\n\
         **When to use**: Locate files by name/path (not content).\n\
         **Tips**:\n\
         - `**/*.rs` (all Rust), `src/**/*.ts`, `**/test_*.py`.\n\
         - Respects .gitignore and skips hidden files/dirs (.git, .venv, ...).\n\
         - Use `path` to limit to a subdir.\n\
         - For content search, use `grep`."
    }
    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("?");
        let n = result
            .content
            .lines()
            .filter(|l| !l.starts_with("..."))
            .count();
        if result.content.starts_with("No files") {
            format!("glob {pattern}：无匹配")
        } else {
            format!("glob {pattern}：{n} 个文件")
        }
    }
    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: GlobArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let root = match args.path {
            Some(ref p) => ctx.env.working_dir.join(p),
            None => ctx.env.working_dir.clone(),
        };
        let glob = match globset::GlobSet::builder()
            .add(match globset::Glob::new(&args.pattern) {
                Ok(g) => g,
                Err(e) => return ToolResult::error(format!("Invalid pattern: {}", e)),
            })
            .build()
        {
            Ok(g) => g,
            Err(e) => return ToolResult::error(format!("Invalid pattern: {}", e)),
        };
        let cancel = ctx.env.cancel.clone();

        let walked = tokio::task::spawn_blocking(move || {
            let walker = ignore::WalkBuilder::new(&root)
                .hidden(true) // 点目录/点文件跳过（ripgrep 默认语义；.git 不再进搜索面）
                .git_ignore(true)
                .build();
            let mut hits: Vec<String> = Vec::new();
            let mut truncated = false;
            let mut cancelled = false;
            for entry in walker.flatten() {
                if cancel.is_cancelled() {
                    cancelled = true;
                    break;
                }
                if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    continue;
                }
                let rel = entry.path().strip_prefix(&root).unwrap_or(entry.path());
                if glob.is_match(rel)
                    && let Some(s) = rel.to_str()
                {
                    hits.push(s.to_string());
                }
                if hits.len() >= MAX_GLOB_RESULTS {
                    truncated = true;
                    break;
                }
            }
            (hits, truncated, cancelled)
        })
        .await;

        let (hits, truncated, cancelled) = match walked {
            Ok(v) => v,
            Err(_) => return ToolResult::error("glob 任务失败".to_string()),
        };
        if hits.is_empty() {
            return ToolResult::ok(if cancelled {
                "已取消。"
            } else {
                "No files matched."
            });
        }
        let mut out = hits.join("\n");
        if truncated {
            out.push_str(&format!(
                "\n... (at least {MAX_GLOB_RESULTS} files, refine pattern)"
            ));
        }
        if cancelled {
            out.push_str("\n(cancelled)");
        }
        ToolResult::ok(out)
    }
}

pub(crate) fn register(reg: &crate::agent::tools::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::source_id::SourceId::builtin("search"),
        std::sync::Arc::new(Glob),
    );
}
