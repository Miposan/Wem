//! 知识库工具 — agent 读写知识库文档块（"AI 共同编辑知识库"的后端底座）
//!
//! 工具通过 ToolContext::store（Arc<SqliteStore>）访问知识库权威存储，
//! 直接映射 BlockStore / DocumentStore trait。daemon 启动时把 store
//! 注入 ToolRegistry（set_store），未注入时这些工具返回明确错误（不 panic）。
//!
//! ## 工具集
//!
//! - document_list        — 列出所有文档（id + 标题），只读
//! - document_read        — 读一篇文档的块（按线性序），只读
//! - document_append_block— 在文档末尾追加一个块（默认段落）
//! - document_update_block— 更新块内容
//! - document_delete_block— 删除块
//!
//! 块级（而非 markdown 级）操作：markdown 序列化层尚未实现（knowledge/mod.rs
//! 注释预留了 markdown 模块），当前 agent 直接读写结构化块，前端编辑器通过
//! block.* 广播实时反映改动（见 task #10）。
//!
//! 只读/写判定：document_list/document_read 只读（可并发批）；其余写操作默认串行。

use std::sync::Arc;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};
use wem_protocol::knowledge::{Block, BlockProperties, BlockType};
use crate::knowledge::storage::{BlockStore, DocumentStore, SqliteStore};

// ─── 参数类型（schemars 生成 input_schema）──────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocListArgs {}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocReadArgs {
    /// 文档 ID（document_list 返回）
    pub doc_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocAppendBlockArgs {
    /// 目标文档 ID
    pub doc_id: String,
    /// 块文本内容
    pub content: String,
    /// 块类型（默认 paragraph；可用 heading/list/code_block/blockquote/callout 等）
    #[serde(default)]
    pub block_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocUpdateBlockArgs {
    pub doc_id: String,
    pub block_id: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocDeleteBlockArgs {
    pub doc_id: String,
    pub block_id: String,
}

// ─── 辅助 ──────────────────────────────────────────────────────

/// 取注入的 store；未注入（daemon 没 set_store）返回错误结果。
fn store_of(ctx: &ToolContext) -> Result<Arc<SqliteStore>, ToolResult> {
    ctx.resources.store
        .clone()
        .ok_or_else(|| ToolResult::error("知识库存储未注入（daemon 需 set_store）"))
}

/// epoch millis 字符串（与 SqliteStore / daemon 的时间戳格式一致）
fn now_millis() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

/// 块 → 单行文本（[block_id] type: content，agent 据此定位 block_id 再编辑）
fn block_line(b: &Block) -> String {
    let indent = "  ".repeat(b.indent as usize);
    let content = b.content.as_deref().unwrap_or("");
    format!("[{}] {}{}: {}", b.block_id, indent, b.block_type.as_str(), content)
}

/// 解析可选 block_type 字符串（非法值返回明确错误）
fn parse_block_type(s: &str) -> Result<BlockType, String> {
    BlockType::from_tag(s).ok_or_else(|| format!("未知 block_type '{s}'"))
}

/// 解析可选 block_type（None = paragraph）
fn parse_opt_block_type(s: Option<&str>) -> Result<BlockType, String> {
    match s {
        Some(t) => parse_block_type(t),
        None => Ok(BlockType::Paragraph),
    }
}

// ─── 工具实现 ──────────────────────────────────────────────────

/// document_list — 列出知识库所有文档（只读）
pub struct DocumentList;

#[async_trait]
impl Tool for DocumentList {
    fn name(&self) -> &str {
        "document_list"
    }
    fn description(&self) -> &str {
        "列出知识库所有文档（id + 标题），用于定位要读/写的文档"
    }
    fn input_schema(&self) -> Value {
        schema_for::<DocListArgs>()
    }
    fn prompt(&self) -> &str {
        "编辑知识库前先用 document_list 找到目标文档的 id。"
    }
    fn summary(&self, _args: &Value, result: &ToolResult) -> String {
        let n = result.content.lines().count();
        format!("列出知识库文档（{n} 行）")
    }
    fn is_concurrency_safe(&self, _args: &Value) -> bool { true }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> ToolResult {
        let store = match store_of(ctx) {
            Ok(s) => s,
            Err(e) => return e,
        };
        match store.list_all_documents() {
            Ok(docs) => {
                if docs.is_empty() {
                    return ToolResult::ok("（知识库暂无文档）");
                }
                let mut out = String::new();
                for d in &docs {
                    let icon = d.icon.as_deref().unwrap_or("📄");
                    let parent = d
                        .parent_doc_id
                        .as_deref()
                        .map(|p| format!("（父 {p}）"))
                        .unwrap_or_default();
                    out.push_str(&format!("{} [{}] {}{}\n", icon, d.doc_id, d.title, parent));
                }
                ToolResult::ok(out)
            }
            Err(e) => ToolResult::error(format!("document_list 失败: {e}")),
        }
    }
}

/// document_read — 读一篇文档的所有块（只读，按线性序）
pub struct DocumentRead;

#[async_trait]
impl Tool for DocumentRead {
    fn name(&self) -> &str {
        "document_read"
    }
    fn description(&self) -> &str {
        "读取一篇知识库文档的全部块（含 block_id 和块类型），编辑前先读"
    }
    fn input_schema(&self) -> Value {
        schema_for::<DocReadArgs>()
    }
    fn prompt(&self) -> &str {
        "编辑文档前先用 document_read 读现状，拿到 block_id 再 document_update_block / document_delete_block。"
    }
    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let id = args.get("doc_id").and_then(|v| v.as_str()).unwrap_or("?");
        format!("读文档 {id}")
    }
    fn is_concurrency_safe(&self, _args: &Value) -> bool { true }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: DocReadArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("参数错误: {e}")),
        };
        let store = match store_of(ctx) {
            Ok(s) => s,
            Err(e) => return e,
        };
        match store.get_document(&a.doc_id) {
            Ok(None) => return ToolResult::soft_error(format!("文档不存在: {}", a.doc_id)),
            Ok(Some(doc)) => {
                let blocks = match store.list_blocks(&a.doc_id) {
                    Ok(b) => b,
                    Err(e) => return ToolResult::error(format!("读块失败: {e}")),
                };
                let mut out = format!("文档「{}」({}) 共 {} 块：\n", doc.title, doc.doc_id, blocks.len());
                for b in &blocks {
                    out.push_str(&block_line(b));
                    out.push('\n');
                }
                ToolResult::ok(out)
            }
            Err(e) => ToolResult::error(format!("document_read 失败: {e}")),
        }
    }
}

/// document_append_block — 在文档末尾追加块
pub struct DocumentAppendBlock;

#[async_trait]
impl Tool for DocumentAppendBlock {
    fn name(&self) -> &str {
        "document_append_block"
    }
    fn description(&self) -> &str {
        "在知识库文档末尾追加一个块（段落/标题/列表/代码块等），返回新块 id"
    }
    fn input_schema(&self) -> Value {
        schema_for::<DocAppendBlockArgs>()
    }
    fn prompt(&self) -> &str {
        "往文档追加内容用 document_append_block（默认段落；标题/列表等用 block_type 指定）。"
    }
    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let id = args.get("doc_id").and_then(|v| v.as_str()).unwrap_or("?");
        format!("追加块到文档 {id}")
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: DocAppendBlockArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("参数错误: {e}")),
        };
        let store = match store_of(ctx) {
            Ok(s) => s,
            Err(e) => return e,
        };
        // 校验文档存在（避免对不存在的文档落孤儿块）
        match store.get_document(&a.doc_id) {
            Ok(None) => return ToolResult::soft_error(format!("文档不存在: {}", a.doc_id)),
            Ok(Some(_)) => {}
            Err(e) => return ToolResult::error(format!("document_append_block 失败: {e}")),
        }
        let block_type = match parse_opt_block_type(a.block_type.as_deref()) {
            Ok(t) => t,
            Err(e) => return ToolResult::error(e),
        };
        let now = now_millis();
        let block = Block {
            block_id: uuid::Uuid::new_v4().to_string(),
            block_type,
            properties: BlockProperties::new(),
            content: Some(a.content),
            ref_id: None,
            indent: 0,
            doc_id: a.doc_id,
            created: now.clone(),
            modified: now,
            author: format!("agent:{}", ctx.ident.session_id),
        };
        match store.create_block(&block) {
            Ok(()) => ToolResult::ok(format!("已追加块 [{}]", block.block_id)),
            Err(e) => ToolResult::error(format!("document_append_block 失败: {e}")),
        }
    }
}

/// document_update_block — 更新块内容
pub struct DocumentUpdateBlock;

#[async_trait]
impl Tool for DocumentUpdateBlock {
    fn name(&self) -> &str {
        "document_update_block"
    }
    fn description(&self) -> &str {
        "更新知识库文档中某个块的内容（block_id 来自 document_read）"
    }
    fn input_schema(&self) -> Value {
        schema_for::<DocUpdateBlockArgs>()
    }
    fn prompt(&self) -> &str {
        "改已有块的内容用 document_update_block；block_id 从 document_read 的 `[id]` 前缀取。"
    }
    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let id = args.get("block_id").and_then(|v| v.as_str()).unwrap_or("?");
        format!("更新块 {id}")
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: DocUpdateBlockArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("参数错误: {e}")),
        };
        let store = match store_of(ctx) {
            Ok(s) => s,
            Err(e) => return e,
        };
        match store.update_block_content(&a.doc_id, &a.block_id, &a.content) {
            Ok(()) => ToolResult::ok(format!("已更新块 [{}]", a.block_id)),
            Err(e) => ToolResult::error(format!("document_update_block 失败: {e}")),
        }
    }
}

/// document_delete_block — 删除块
pub struct DocumentDeleteBlock;

#[async_trait]
impl Tool for DocumentDeleteBlock {
    fn name(&self) -> &str {
        "document_delete_block"
    }
    fn description(&self) -> &str {
        "删除知识库文档中的某个块（block_id 来自 document_read）"
    }
    fn input_schema(&self) -> Value {
        schema_for::<DocDeleteBlockArgs>()
    }
    fn prompt(&self) -> &str {
        "删除块用 document_delete_block；block_id 从 document_read 的 `[id]` 前缀取。"
    }
    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let id = args.get("block_id").and_then(|v| v.as_str()).unwrap_or("?");
        format!("删除块 {id}")
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: DocDeleteBlockArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("参数错误: {e}")),
        };
        let store = match store_of(ctx) {
            Ok(s) => s,
            Err(e) => return e,
        };
        match store.delete_block(&a.doc_id, &a.block_id) {
            Ok(()) => ToolResult::ok(format!("已删除块 [{}]", a.block_id)),
            Err(e) => ToolResult::error(format!("document_delete_block 失败: {e}")),
        }
    }
}

// ─── 单元测试 ──────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::{ToolEnv, ToolIdent, ToolResources};
    use crate::agent::exec::ExecManager;
    use crate::agent::tools::file_tracker::FileReadTracker;
    use wem_protocol::knowledge::Document;
    use crate::repo::init_memory_db;

    /// 构造最小 ToolContext（注入 store 或 None）
    fn test_ctx(store: Option<Arc<SqliteStore>>) -> ToolContext {
        let (progress, _) = tokio::sync::broadcast::channel(1);
        let task_reg = Arc::new(crate::agent::tasks::TaskRegistry::new());
        ToolContext {
            ident: ToolIdent {
                call_id: "test-call".to_string(),
                session_id: "test".to_string(),
                agent_id: "main".to_string(),
            },
            env: ToolEnv {
                working_dir: std::path::PathBuf::from("."),
                cancel: tokio_util::sync::CancellationToken::new(),
                session_cancel: tokio_util::sync::CancellationToken::new(),
                context_used: 0,
                context_max: 0,
            },
            resources: ToolResources {
                exec: Arc::new(ExecManager::new(task_reg.clone())),
                background: Arc::new(crate::agent::exec::BackgroundTaskManager::new(task_reg.clone())),
                tasks: task_reg,
                file_tracker: Arc::new(FileReadTracker::new()),
                store,
            },
            progress,
        }
    }

    /// 建一个内存 store + 一篇测试文档，返回 (store, doc_id)
    fn test_store_with_doc() -> (Arc<SqliteStore>, String) {
        let store = Arc::new(SqliteStore::new(init_memory_db()));
        let doc = Document {
            doc_id: "d1".to_string(),
            title: "测试文档".to_string(),
            icon: None,
            file_ids: Vec::new(),
            tags: Vec::new(),
            parent_doc_id: None,
            created: "0".into(),
            modified: "0".into(),
            author: "test".into(),
            permission: None,
        };
        store.create_document(&doc).unwrap();
        (store, "d1".to_string())
    }

    /// append → read 往返：追加的块能在 document_read 里读回
    #[tokio::test]
    async fn append_then_read_roundtrip() {
        let (store, doc_id) = test_store_with_doc();
        let ctx = test_ctx(Some(store.clone()));

        let r = DocumentAppendBlock
            .execute(serde_json::json!({ "doc_id": doc_id, "content": "第一段" }), &ctx)
            .await;
        assert!(!r.is_error(), "append 应成功: {}", r.content);

        let r = DocumentRead.execute(serde_json::json!({ "doc_id": doc_id }), &ctx).await;
        assert!(!r.is_error(), "read 应成功: {}", r.content);
        assert!(r.content.contains("第一段"), "read 应包含追加内容: {}", r.content);
        assert!(r.content.contains("paragraph"), "默认块类型应为 paragraph: {}", r.content);
    }

    /// update → read：改块内容后读回新内容
    #[tokio::test]
    async fn update_block_roundtrip() {
        let (store, doc_id) = test_store_with_doc();
        let ctx = test_ctx(Some(store.clone()));

        // 追加拿到 block_id
        let r = DocumentAppendBlock
            .execute(serde_json::json!({ "doc_id": doc_id, "content": "旧内容" }), &ctx)
            .await;
        assert!(!r.is_error());
        // 从结果文本里抠 block_id（"[uuid]"）
        let block_id = r
            .content
            .trim_start_matches("已追加块 [")
            .trim_end_matches(']')
            .to_string();
        assert!(!block_id.is_empty());

        // 更新
        let r = DocumentUpdateBlock
            .execute(
                serde_json::json!({ "doc_id": doc_id, "block_id": block_id, "content": "新内容" }),
                &ctx,
            )
            .await;
        assert!(!r.is_error(), "update 应成功: {}", r.content);

        // 读回验证
        let r = DocumentRead.execute(serde_json::json!({ "doc_id": doc_id }), &ctx).await;
        assert!(r.content.contains("新内容"), "read 应包含新内容: {}", r.content);
        assert!(!r.content.contains("旧内容"), "旧内容应被覆盖: {}", r.content);
    }

    /// delete → read：删块后读不到
    #[tokio::test]
    async fn delete_block_roundtrip() {
        let (store, doc_id) = test_store_with_doc();
        let ctx = test_ctx(Some(store.clone()));

        let r = DocumentAppendBlock
            .execute(serde_json::json!({ "doc_id": doc_id, "content": "待删除" }), &ctx)
            .await;
        let block_id = r
            .content
            .trim_start_matches("已追加块 [")
            .trim_end_matches(']')
            .to_string();

        let r = DocumentDeleteBlock
            .execute(serde_json::json!({ "doc_id": doc_id, "block_id": block_id }), &ctx)
            .await;
        assert!(!r.is_error(), "delete 应成功: {}", r.content);

        let r = DocumentRead.execute(serde_json::json!({ "doc_id": doc_id }), &ctx).await;
        assert!(!r.content.contains("待删除"), "删除后不应再读到: {}", r.content);
    }

    /// store 未注入 → 返回明确错误（不 panic）
    #[tokio::test]
    async fn missing_store_returns_error() {
        let ctx = test_ctx(None);
        let r = DocumentRead.execute(serde_json::json!({ "doc_id": "d1" }), &ctx).await;
        assert!(r.is_error(), "store 未注入应返回错误");
        assert!(r.content.contains("未注入"), "错误信息应提示未注入: {}", r.content);
    }

    /// document_list 只读：列出刚建的文档
    #[tokio::test]
    async fn document_list_lists_documents() {
        let (store, _doc_id) = test_store_with_doc();
        let ctx = test_ctx(Some(store.clone()));

        let r = DocumentList.execute(serde_json::json!({}), &ctx).await;
        assert!(!r.is_error(), "document_list 应成功: {}", r.content);
        assert!(r.content.contains("测试文档"), "应列出文档标题: {}", r.content);
    }
}
