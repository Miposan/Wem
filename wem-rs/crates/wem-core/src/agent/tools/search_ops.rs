//! 搜索工具 —— Glob（文件名匹配）+ Grep（内容搜索）
//!
//! 用 ignore crate（ripgrep 内核）做 gitignore 感知遍历，
//! globset 做文件名模式匹配，regex 做内容搜索。
//! 对标 Claude Code 的 Glob/Grep：agent 探索代码库的基石，比 shell_exec rg 更可靠。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolContext, ToolResult, schema_for, parse_tool_args};

/// 结果上限（避免超大输出撑爆上下文）
const MAX_RESULTS: usize = 100;

// ─── Glob：按文件名/路径模式找文件 ─────────────────────────────

pub struct Glob;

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
    fn name(&self) -> &str { "glob" }
    fn description(&self) -> &str { "Find files by name/path pattern (gitignore-aware)" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<GlobArgs>() }
    fn prompt(&self) -> &str {
        "Find files matching a glob pattern.\n\
         **When to use**: Locate files by name/path (not content).\n\
         **Tips**:\n\
         - `**/*.rs` (all Rust), `src/**/*.ts`, `**/test_*.py`.\n\
         - Respects .gitignore (skips target/node_modules/.git).\n\
         - Use `path` to limit to a subdir.\n\
         - For content search, use `grep`."
    }
    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("?");
        let n = result.content.lines().filter(|l| !l.starts_with("...")).count();
        if result.content.starts_with("No files") { format!("glob {pattern}：无匹配") } else { format!("glob {pattern}：{n} 个文件") }
    }
    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool { true }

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

        let walker = ignore::WalkBuilder::new(&root)
            .hidden(false)
            .git_ignore(true)
            .build();

        let mut hits = Vec::new();
        for entry in walker.flatten() {
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let rel = entry.path().strip_prefix(&root).unwrap_or(entry.path());
            if glob.is_match(rel)
                && let Some(s) = rel.to_str() {
                    hits.push(s.to_string());
                }
            if hits.len() >= MAX_RESULTS {
                break;
            }
        }

        if hits.is_empty() {
            return ToolResult::ok("No files matched.");
        }
        let mut out = hits.join("\n");
        if hits.len() >= MAX_RESULTS {
            out.push_str("\n... (truncated, refine pattern)");
        }
        ToolResult::ok(out)
    }
}

// ─── Grep：按正则搜文件内容 ───────────────────────────────────

pub struct Grep;

#[derive(Deserialize, JsonSchema)]
struct GrepArgs {
    /// 正则模式（如 fn main 字面量，\bfoo\b 词边界）
    pattern: String,
    /// 限定文件 glob（如 *.rs），可选
    #[serde(default)]
    glob: Option<String>,
    /// 限定子目录，可选
    #[serde(default)]
    path: Option<String>,
    /// 上下文行数：匹配行前后各带 N 行（默认 0 = 只显示匹配行）
    #[serde(default)]
    context: Option<usize>,
}

#[async_trait]
impl Tool for Grep {
    fn name(&self) -> &str { "grep" }
    fn description(&self) -> &str { "Search file contents by regex (gitignore-aware)" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<GrepArgs>() }
    fn prompt(&self) -> &str {
        "Search file contents by regex.\n\
         **When to use**: Find where text/pattern appears in files.\n\
         **Tips**:\n\
         - `pattern` is a regex (`fn main` literal, `\\bfoo\\b` word boundary).\n\
         - `glob` limits file types (e.g. `*.rs`).\n\
         - `context` (N) shows N lines before/after each match — use when you need surrounding code.\n\
         - Respects .gitignore.\n\
         - Returns `file:line: match`. For file names, use `glob`."
    }
    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("?");
        let n = result.content.lines().filter(|l| l.contains(':')).count();
        if result.is_error() { format!("grep {pattern} 失败") } else { format!("grep {pattern}：{n} 处命中") }
    }
    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: GrepArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let re = match regex::Regex::new(&args.pattern) {
            Ok(r) => r,
            Err(e) => return ToolResult::error(format!("Invalid regex: {}", e)),
        };
        let root = match args.path {
            Some(ref p) => ctx.env.working_dir.join(p),
            None => ctx.env.working_dir.clone(),
        };
        let file_glob = match args.glob {
            Some(ref g) => globset::GlobSet::builder()
                .add(match globset::Glob::new(g) {
                    Ok(glob) => glob,
                    Err(e) => return ToolResult::error(format!("Invalid glob: {}", e)),
                })
                .build()
                .ok(),
            None => None,
        };
        let ctx_lines = args.context.unwrap_or(0);

        let walker = ignore::WalkBuilder::new(&root)
            .hidden(false)
            .git_ignore(true)
            .build();

        let mut hits: Vec<String> = Vec::new();
        'outer: for entry in walker.flatten() {
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let rel = entry.path().strip_prefix(&root).unwrap_or(entry.path());
            if let Some(ref fg) = file_glob
                && !fg.is_match(rel) {
                    continue;
                }
            // 读文件搜（同步，Grep 通常快；超大文件靠 MAX_RESULTS 截断）
            let Ok(content) = std::fs::read_to_string(entry.path()) else { continue };
            let lines: Vec<&str> = content.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if re.is_match(line) {
                    let rel_s = rel.to_str().unwrap_or("?");
                    if ctx_lines == 0 {
                        // 无上下文：只显示匹配行
                        let snippet = if line.len() > 200 {
                            format!("{}...", &line[..line.floor_char_boundary(200)])
                        } else {
                            line.to_string()
                        };
                        hits.push(format!("{}:{}: {}", rel_s, i + 1, snippet));
                    } else {
                        // 带上下文：匹配行标 > ，上下文行标 - （agent 能区分哪个是命中）
                        let start = i.saturating_sub(ctx_lines);
                        let end = (i + ctx_lines + 1).min(lines.len());
                        let mut block = String::new();
                        for (j, line) in lines.iter().enumerate().take(end).skip(start) {
                            let marker = if j == i { ">" } else { "-" };
                            block.push_str(&format!("{rel_s}:{}: {marker} {}\n", j + 1, line));
                        }
                        hits.push(block.trim_end().to_string());
                    }
                    if hits.len() >= MAX_RESULTS {
                        break 'outer;
                    }
                }
            }
        }

        if hits.is_empty() {
            return ToolResult::ok("No matches.");
        }
        let mut out = hits.join("\n");
        if hits.len() >= MAX_RESULTS {
            out.push_str("\n... (truncated, narrow pattern/glob)");
        }
        ToolResult::ok(out)
    }
}

