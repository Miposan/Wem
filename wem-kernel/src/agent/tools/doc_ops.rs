//! Doc Tools — Agent 访问 Wem 文档系统的工具
//!
//! doc_list:  列出文档（根目录或指定父文档下）
//! doc_get:   读取文档内容（Markdown 格式）
//! doc_search: 全文搜索文档

use async_trait::async_trait;
use serde::Deserialize;

use super::{Tool, ToolContext, ToolResult};

// ─── DocList ──────────────────────────────────────────────────

pub struct DocList;

#[derive(Deserialize)]
struct DocListArgs {
    parent_id: Option<String>,
}

#[async_trait]
impl Tool for DocList {
    fn name(&self) -> &str { "doc_list" }
    fn description(&self) -> &str { "List documents in the Wem knowledge base" }
    fn prompt(&self) -> &str {
        "List documents in the Wem knowledge base.\n\
         **When to use**: When you need to see what documents exist, browse the document tree, or find a document by name.\n\
         **Tips**:\n\
         - Without `parent_id`, lists root-level documents.\n\
         - With `parent_id`, lists child documents under that document.\n\
         - Returns document id, title, and icon for each document."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "parent_id": {
                    "type": "string",
                    "description": "Parent document ID. Omit to list root-level documents."
                }
            }
        })
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: DocListArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        let result = match args.parent_id {
            Some(ref pid) => {
                match crate::block_system::service::document::get_document_children(db, pid) {
                    Ok(r) => r.children,
                    Err(e) => return ToolResult::error(format!("Failed to list documents: {}", e)),
                }
            }
            None => {
                match crate::block_system::service::document::list_root_documents(db) {
                    Ok(docs) => docs,
                    Err(e) => return ToolResult::error(format!("Failed to list root documents: {}", e)),
                }
            }
        };

        if result.is_empty() {
            return ToolResult::ok("No documents found.");
        }

        let mut lines = Vec::new();
        for doc in &result {
            let title = String::from_utf8_lossy(&doc.content);
            let icon = doc.properties.get("icon").map(|s| s.as_str()).unwrap_or("📄");
            lines.push(format!("{} {} (id: {})", icon, title, doc.id));
        }
        ToolResult::ok(lines.join("\n"))
    }
}

// ─── DocGet ───────────────────────────────────────────────────

pub struct DocGet;

#[derive(Deserialize)]
struct DocGetArgs {
    /// 文档 ID（如 "a1b2c3..."）或文档路径（如 "/笔记/Rust学习"）
    document_id: Option<String>,
    path: Option<String>,
}

#[async_trait]
impl Tool for DocGet {
    fn name(&self) -> &str { "doc_get" }
    fn description(&self) -> &str { "Read a document's content as Markdown by ID or path" }
    fn prompt(&self) -> &str {
        "Read a document's content from the Wem knowledge base.\n\
         **When to use**: When you need to read a document's content, understand its structure, or extract information from it.\n\
         **Tips**:\n\
         - Use `document_id` to read by ID (from `doc_list` or `doc_search` results).\n\
         - Use `path` to read by document path (e.g. `\"/笔记/Rust学习\"`).\n\
         - Paths start with `/` and use `/` as separator.\n\
         - Returns the full document content in Markdown format."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "document_id": {
                    "type": "string",
                    "description": "The document ID to read"
                },
                "path": {
                    "type": "string",
                    "description": "Document path, e.g. \"/笔记/Rust学习\""
                }
            }
        })
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(db) = &ctx.db else {
            return ToolResult::error("Database not available");
        };

        let args: DocGetArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("Invalid arguments: {}", e)),
        };

        let id_or_path = match (&args.document_id, &args.path) {
            (Some(id), _) => id.clone(),
            (None, Some(path)) => path.clone(),
            (None, None) => return ToolResult::error("Must provide either document_id or path"),
        };

        match crate::block_system::service::document::read_doc_markdown(db, &id_or_path) {
            Ok(content) => ToolResult::ok(content),
            Err(e) => ToolResult::error(format!("Failed to read document: {}", e)),
        }
    }
}

// ─── DocSearch ────────────────────────────────────────────────

pub struct DocSearch;

#[derive(Deserialize)]
struct DocSearchArgs {
    query: String,
}

#[async_trait]
impl Tool for DocSearch {
    fn name(&self) -> &str { "doc_search" }
    fn description(&self) -> &str { "Search documents by keyword" }
    fn prompt(&self) -> &str {
        "Search documents in the Wem knowledge base by keyword.\n\
         **When to use**: When you need to find documents containing specific text or topics.\n\
         **Tips**:\n\
         - Supports Chinese and English keywords.\n\
         - Returns matching documents with title, ID, and a snippet showing the match context.\n\
         - Use `doc_get` with the returned ID to read the full document."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Search keywords"
                }
            },
            "required": ["query"]
        })
    }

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
                    return ToolResult::ok(format!("No documents found matching \"{}\".", args.query));
                }
                let mut lines = Vec::new();
                for r in &results {
                    let icon = r.icon.as_deref().unwrap_or("📄");
                    lines.push(format!("{} {} (id: {})", icon, r.title, r.id));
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
