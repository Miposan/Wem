//! Doc Tools — Block System 的文档接口（纯路径）
//!
//! doc_list/doc_get/doc_search 为只读（override is_read_only = true）；
//! doc_write 为写（分类默认）。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolCategory, ToolContext, ToolResult, schema_for};

// ─── DocList ──────────────────────────────────────────────────

pub struct DocList;

#[derive(Deserialize, JsonSchema)]
struct DocListArgs {
    /// Directory path. Omit to list root-level documents.
    #[serde(default)]
    path: Option<String>,
}

#[async_trait]
impl Tool for DocList {
    fn name(&self) -> &str { "doc_list" }
    fn description(&self) -> &str { "List documents under a path" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<DocListArgs>() }
    fn prompt(&self) -> &str {
        "List documents under a given path in the knowledge base.\n\
         Omit `path` to list root-level documents.\n\
         Returns each document's icon, title, and path."
    }
    fn category(&self) -> ToolCategory { ToolCategory::Knowledge }
    fn is_read_only(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: DocListArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        let docs = match args.path {
            Some(ref p) => {
                let clean = p.trim_start_matches('/');
                if clean.is_empty() {
                    crate::block_system::service::document::list_root_documents(db)
                } else {
                    crate::block_system::service::document::get_document_children(db, clean)
                        .map(|r| r.children)
                }
            }
            None => crate::block_system::service::document::list_root_documents(db),
        };

        let docs = match docs {
            Ok(d) => d,
            Err(e) => return ToolResult::error(format!("Failed to list: {}", e)),
        };

        if docs.is_empty() {
            return ToolResult::ok("No documents found.");
        }

        let prefix = args.path
            .map(|p| p.trim_start_matches('/').to_string())
            .unwrap_or_default();
        let mut lines = Vec::new();
        for doc in &docs {
            let title = String::from_utf8_lossy(&doc.content);
            let icon = doc.properties.get("icon").map(|s| s.as_str()).unwrap_or("📄");
            let child_path = if prefix.is_empty() {
                title.to_string()
            } else {
                format!("{}/{}", prefix, title)
            };
            lines.push(format!("{} {} → /{}", icon, title, child_path));
        }
        ToolResult::ok(lines.join("\n"))
    }
}

// ─── DocGet ───────────────────────────────────────────────────

pub struct DocGet;

#[derive(Deserialize, JsonSchema)]
struct DocGetArgs {
    /// Document path, e.g. "/笔记/Rust学习"
    path: String,
}

#[async_trait]
impl Tool for DocGet {
    fn name(&self) -> &str { "doc_get" }
    fn description(&self) -> &str { "Read a document by path" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<DocGetArgs>() }
    fn prompt(&self) -> &str {
        "Read a document's content by its path.\n\
         Returns the full content in Markdown format."
    }
    fn category(&self) -> ToolCategory { ToolCategory::Knowledge }
    fn is_read_only(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: DocGetArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        let clean = args.path.trim_start_matches('/');
        match crate::block_system::service::document::read_doc_markdown(db, clean) {
            Ok(content) => ToolResult::ok(content),
            Err(e) => ToolResult::error(format!("Failed to read {}: {}", args.path, e)),
        }
    }
}

// ─── DocWrite ─────────────────────────────────────────────────

pub struct DocWrite;

#[derive(Deserialize, JsonSchema)]
struct DocWriteArgs {
    /// Document path
    path: String,
    /// Document content in Markdown
    content: String,
}

#[async_trait]
impl Tool for DocWrite {
    fn name(&self) -> &str { "doc_write" }
    fn description(&self) -> &str { "Write to a document by path (create or update)" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<DocWriteArgs>() }
    fn prompt(&self) -> &str {
        "Write content to a document by path.\n\
         If the document exists, it will be updated. If not, it will be created.\n\
         Parent directories are created automatically."
    }
    fn category(&self) -> ToolCategory { ToolCategory::Knowledge }
    // is_read_only 用分类默认 false（写操作）

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: DocWriteArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        let clean = args.path.trim_start_matches('/');
        match crate::block_system::service::document::write_doc_markdown(db, clean, &args.content) {
            Ok(()) => ToolResult::ok(format!("Written to /{}", clean)),
            Err(e) => ToolResult::error(format!("Failed to write {}: {}", args.path, e)),
        }
    }
}

// ─── DocSearch ────────────────────────────────────────────────

pub struct DocSearch;

#[derive(Deserialize, JsonSchema)]
struct DocSearchArgs {
    /// Search keywords
    query: String,
}

#[async_trait]
impl Tool for DocSearch {
    fn name(&self) -> &str { "doc_search" }
    fn description(&self) -> &str { "Search documents by keyword" }
    fn input_schema(&self) -> serde_json::Value { schema_for::<DocSearchArgs>() }
    fn prompt(&self) -> &str {
        "Search documents in the knowledge base by keyword.\n\
         Returns matching documents with path and snippet.\n\
         Use `doc_get` with the path to read the full document."
    }
    fn category(&self) -> ToolCategory { ToolCategory::Knowledge }
    fn is_read_only(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: DocSearchArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        match crate::block_system::service::search::search(db, &args.query) {
            Ok(results) => {
                if results.is_empty() {
                    return ToolResult::ok(format!("No results for \"{}\".", args.query));
                }
                let mut lines = Vec::new();
                for r in &results {
                    let icon = r.icon.as_deref().unwrap_or("📄");
                    lines.push(format!("{} {} → /{}", icon, r.title, r.title));
                    if !r.snippet.is_empty() {
                        lines.push(format!("  {}", r.snippet));
                    }
                }
                ToolResult::ok(lines.join("\n"))
            }
            Err(e) => ToolResult::error(format!("Search failed: {}", e)),
        }
    }
}
