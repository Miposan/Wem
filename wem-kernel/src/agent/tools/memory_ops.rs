//! Memory Tools — Workspace 记忆操作（直接调用 Block System）
//!
//! memory_get:    读取 workspace 文档（workspace 相对路径）
//! memory_search: 搜索 workspace 记忆
//! memory_write:  写入 workspace 文档

use async_trait::async_trait;
use serde::Deserialize;

use super::{Tool, ToolContext, ToolResult};

const WEM_PREFIX: &str = "wem/";

fn ws_path(relative: &str) -> String {
    format!("{}{}", WEM_PREFIX, relative.trim_start_matches('/'))
}

// ─── MemoryGet ────────────────────────────────────────────────

pub struct MemoryGet;

#[derive(Deserialize)]
struct MemoryGetArgs {
    path: String,
}

#[async_trait]
impl Tool for MemoryGet {
    fn name(&self) -> &str { "memory_get" }
    fn description(&self) -> &str { "Read a workspace document by relative path" }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Workspace-relative path, e.g. \"soul\", \"longterm/global\", \"daily/2026-05-05\""
                }
            },
            "required": ["path"]
        })
    }
    fn prompt(&self) -> &str {
        "Read a workspace document by its relative path under /wem/.\n\
         Examples: \"soul\" → personality, \"user\" → user profile,\n\
         \"longterm/global\" → curated long-term memory,\n\
         \"daily/2026-05-05\" → daily note."
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: MemoryGetArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        match crate::block_system::service::document::read_doc_markdown(db, &ws_path(&args.path)) {
            Ok(content) => {
                if content.trim().is_empty() {
                    ToolResult::ok(format!("({} is empty)", args.path))
                } else {
                    ToolResult::ok(content)
                }
            }
            Err(e) => ToolResult::error(format!("Failed to read {}: {}", args.path, e)),
        }
    }
}

// ─── MemorySearch ─────────────────────────────────────────────

pub struct MemorySearch;

#[derive(Deserialize)]
struct MemorySearchArgs {
    query: String,
}

#[async_trait]
impl Tool for MemorySearch {
    fn name(&self) -> &str { "memory_search" }
    fn description(&self) -> &str { "Search workspace memory documents" }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Search query"
                }
            },
            "required": ["query"]
        })
    }
    fn prompt(&self) -> &str {
        "Search across all workspace memory documents (longterm + daily notes).\n\
         Returns matching documents with path and snippet."
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: MemorySearchArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        match crate::block_system::service::search::search(db, &args.query) {
            Ok(results) => {
                if results.is_empty() {
                    ToolResult::ok("No results found.")
                } else {
                    let mut lines = Vec::new();
                    for r in results.iter().take(10) {
                        let icon = r.icon.as_deref().unwrap_or("📄");
                        lines.push(format!("{} {} → /{}", icon, r.title, r.title));
                        if !r.snippet.is_empty() {
                            lines.push(format!("  {}", r.snippet));
                        }
                    }
                    ToolResult::ok(lines.join("\n"))
                }
            }
            Err(e) => ToolResult::error(format!("Search failed: {}", e)),
        }
    }
}

// ─── MemoryWrite ──────────────────────────────────────────────

pub struct MemoryWrite;

#[derive(Deserialize)]
struct MemoryWriteArgs {
    path: String,
    content: String,
}

#[async_trait]
impl Tool for MemoryWrite {
    fn name(&self) -> &str { "memory_write" }
    fn description(&self) -> &str { "Write to a workspace document (create or update)" }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Workspace-relative path, e.g. \"user\", \"daily/2026-05-05\""
                },
                "content": {
                    "type": "string",
                    "description": "Document content in Markdown"
                }
            },
            "required": ["path", "content"]
        })
    }
    fn prompt(&self) -> &str {
        "Write content to a workspace document.\n\
         If the document exists, it will be updated. If not, it will be created.\n\
         Use this to update user profile, save daily notes, or write long-term memory."
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: MemoryWriteArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        match crate::block_system::service::document::write_doc_markdown(db, &ws_path(&args.path), &args.content) {
            Ok(()) => ToolResult::ok(format!("Written to {}", args.path)),
            Err(e) => ToolResult::error(format!("Failed to write {}: {}", args.path, e)),
        }
    }
}
