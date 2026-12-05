//! grep — 按正则搜文件内容（gitignore 感知）。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// 单文件读取上限（超过跳过：生成代码、压缩产物不搜）
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;

pub(crate) struct Grep;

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
    /// 上下文行数：匹配行前后各带 N 行（默认 0 = 只显示匹配行；仅 content 模式）
    #[serde(default)]
    context: Option<usize>,
    /// 输出模式：content（默认，file:line: 文本）/ files_with_matches（文件清单）/ count（每文件命中数）
    #[serde(default)]
    output_mode: Option<String>,
    /// 大小写不敏感（默认 false）
    #[serde(default)]
    case_insensitive: Option<bool>,
    /// 结果上限（默认 250；files/count 模式按文件数、content 模式按行数）
    #[serde(default)]
    head_limit: Option<usize>,
}

#[async_trait]
impl Tool for Grep {
    fn aliases(&self) -> &'static [&'static str] {
        &["search", "ripgrep", "rg", "grepsearch", "searchfiles"]
    }

    fn name(&self) -> &str {
        "grep"
    }
    fn description(&self) -> &str {
        "Search file contents by regex (gitignore-aware)"
    }
    fn input_schema(&self) -> serde_json::Value {
        schema_for::<GrepArgs>()
    }
    fn prompt(&self) -> &str {
        "Search file contents by regex.\n\
         **When to use**: Find where text/pattern appears in files.\n\
         **Tips**:\n\
         - `pattern` is a regex (`fn main` literal, `\\bfoo\\b` word boundary); \
           set `case_insensitive` for case-insensitive search.\n\
         - `output_mode`: `content` (default, `file:line: text`), `files_with_matches` \
           (file list — cheapest way to answer \"which files use X\"), `count` (per-file counts).\n\
         - `glob` limits file types (e.g. `*.rs`); `path` limits to a subdir.\n\
         - `context` (N) shows N lines before/after each match.\n\
         - `head_limit` caps results (default 250) — when truncated the summary tells you \
           the true total so you can narrow down.\n\
         - Respects .gitignore and skips hidden files/dirs."
    }
    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String {
        let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("?");
        if result.is_error() {
            return format!("grep {pattern} 失败");
        }
        // 末行的统计提示（"... N hits total ..."）优先；否则粗数行
        if let Some(last) = result.content.lines().last()
            && let Some(rest) = last.strip_prefix("... ")
        {
            return format!("grep {pattern}：{rest}");
        }
        let n = result.content.lines().filter(|l| l.contains(':')).count();
        format!("grep {pattern}：{n} 处命中")
    }
    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let args: GrepArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid args: {}", e)),
        };
        let mode = args.output_mode.clone().unwrap_or_else(|| "content".into());
        if !matches!(mode.as_str(), "content" | "files_with_matches" | "count") {
            return ToolResult::error(format!(
                "Invalid output_mode '{mode}': use content, files_with_matches, or count"
            ));
        }
        let limit = args.head_limit.unwrap_or(250).max(1);
        let re = match regex::RegexBuilder::new(&args.pattern)
            .case_insensitive(args.case_insensitive.unwrap_or(false))
            .build()
        {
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
        let cancel = ctx.env.cancel.clone();

        // 遍历 + 读取整体进阻塞线程：不占 runtime worker；块内周期检查取消
        let searched = tokio::task::spawn_blocking(move || {
            let walker = ignore::WalkBuilder::new(&root)
                .hidden(true) // 点目录/点文件跳过（.git 不再进搜索面）
                .git_ignore(true)
                .build();
            let mut hits: Vec<String> = Vec::new(); // content 模式
            let mut files: Vec<String> = Vec::new(); // files_with_matches 模式
            let mut counts: Vec<(String, usize)> = Vec::new(); // count 模式
            let mut total = 0usize;
            let mut truncated = false;
            let mut cancelled = false;

            'outer: for entry in walker.flatten() {
                if cancel.is_cancelled() {
                    cancelled = true;
                    break;
                }
                if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    continue;
                }
                // 单文件上限：超大文件（生成代码/压缩产物）跳过
                if entry
                    .metadata()
                    .map(|m| m.len() > MAX_FILE_BYTES)
                    .unwrap_or(false)
                {
                    continue;
                }
                let rel = entry.path().strip_prefix(&root).unwrap_or(entry.path());
                if let Some(ref fg) = file_glob
                    && !fg.is_match(rel)
                {
                    continue;
                }
                let Ok(content) = std::fs::read_to_string(entry.path()) else {
                    continue;
                };
                let rel_s = rel.to_str().unwrap_or("?").to_string();
                let lines: Vec<&str> = content.lines().collect();
                let mut file_hits = 0usize;
                for (i, line) in lines.iter().enumerate() {
                    if !re.is_match(line) {
                        continue;
                    }
                    file_hits += 1;
                    total += 1;
                    match mode.as_str() {
                        "files_with_matches" => {
                            files.push(rel_s.clone());
                            break; // 每文件一次
                        }
                        "count" => {}
                        _ => {
                            if hits.len() < limit {
                                if ctx_lines == 0 {
                                    let snippet = if line.len() > 200 {
                                        format!("{}...", &line[..line.floor_char_boundary(200)])
                                    } else {
                                        line.to_string()
                                    };
                                    hits.push(format!("{}:{}: {}", rel_s, i + 1, snippet));
                                } else {
                                    // 带上下文：命中行标 >，上下文行标 -
                                    let start = i.saturating_sub(ctx_lines);
                                    let end = (i + ctx_lines + 1).min(lines.len());
                                    let mut block = String::new();
                                    for (j, l) in lines.iter().enumerate().take(end).skip(start) {
                                        let marker = if j == i { ">" } else { "-" };
                                        block.push_str(&format!(
                                            "{rel_s}:{}: {marker} {}\n",
                                            j + 1,
                                            l
                                        ));
                                    }
                                    hits.push(block.trim_end().to_string());
                                }
                            } else {
                                truncated = true;
                            }
                        }
                    }
                }
                if mode == "count" && file_hits > 0 {
                    counts.push((rel_s, file_hits));
                    if counts.len() >= limit {
                        truncated = true;
                    }
                }
                if mode == "files_with_matches" && files.len() >= limit {
                    truncated = true;
                }
                if truncated {
                    break 'outer;
                }
            }
            (mode, hits, files, counts, total, truncated, cancelled)
        })
        .await;

        let (mode, hits, files, counts, total, truncated, cancelled) = match searched {
            Ok(v) => v,
            Err(_) => return ToolResult::error("grep 任务失败".to_string()),
        };

        // 按模式组装输出；截断时给出真实总数（模型据此判断「只有这些」是否成立）
        let mut out = match mode.as_str() {
            "files_with_matches" => files.join("\n"),
            "count" => {
                let mut s = counts
                    .iter()
                    .map(|(f, n)| format!("{f}: {n}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !s.is_empty() {
                    s.push_str(&format!(
                        "\n({} matches across {} files)",
                        total,
                        counts.len()
                    ));
                }
                s
            }
            _ => hits.join("\n"),
        };
        if out.is_empty() {
            out = if cancelled {
                "已取消。".to_string()
            } else {
                "No matches.".to_string()
            };
        } else if truncated {
            out.push_str(&format!(
                "\n... {total} hits total, showing first {limit}——narrow the pattern"
            ));
        } else if total > 0 && mode != "count" {
            out.push_str(&format!("\n... {total} hits total"));
        }
        if cancelled {
            out.push_str("\n(cancelled)");
        }
        ToolResult::ok(out)
    }
}

pub(crate) fn register(reg: &crate::agent::tools::registry::ToolRegistry) {
    reg.register_in(
        crate::agent::tool_source::ToolSource::builtin("search"),
        std::sync::Arc::new(Grep),
    );
}
