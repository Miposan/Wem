//! documents.* / blocks.* RPC handler —— 知识库 CRUD
//!
//! 纯适配层：参数解码 → store 调用 → 结果序列化。定位/级联等业务语义
//! 在 store 层（SqliteStore::create_block_at 等），这里不含业务逻辑。

use serde::Deserialize;
use serde_json::{json, Value};

use wem_core::error::AppError;
use wem_core::knowledge::storage::{BlockStore, DocumentStore};
use wem_protocol::knowledge::{Block, BlockProperties, BlockType, Document, MoveTarget};

use super::{decode, to_value, WsState};

// ─── documents 参数 ──────────────────────────────────────────────

#[derive(Deserialize)]
struct CreateDocumentParams {
    /// 前端生成的稳定 ID（uuid）；后端不生成，避免引入 uuid 依赖
    doc_id: String,
    title: String,
    parent: Option<String>,
    icon: Option<String>,
}

#[derive(Deserialize)]
struct IdParams {
    id: String,
}

#[derive(Deserialize)]
struct RenameDocumentParams {
    id: String,
    title: String,
}

#[derive(Deserialize)]
struct MoveDocumentParams {
    id: String,
    parent: Option<String>,
}

// ─── blocks 参数 ─────────────────────────────────────────────────

#[derive(Deserialize)]
struct DocIdParams {
    doc_id: String,
}

/// 全文搜索默认返回数量上限（limit 未指定时使用）
const DEFAULT_SEARCH_LIMIT: usize = 50;

/// 全文搜索参数（blocks.search）
#[derive(Deserialize)]
struct SearchParams {
    query: String,
    /// 限定文档（None = 跨整个知识库搜索）
    doc_id: Option<String>,
    /// 返回数量上限（默认 DEFAULT_SEARCH_LIMIT）
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct CreateBlockParams {
    doc_id: String,
    block_id: String,
    block_type: Option<String>,
    content: Option<String>,
    /// 类型相关属性（heading.level / code_block.language / list.ordered / ...）
    #[serde(default)]
    properties: BlockProperties,
    /// 列表缩进级别（Markdown 语义；非列表块为 0）
    #[serde(default)]
    indent: u32,
    /// 排到指定兄弟块之后（优先级高于 before）
    after: Option<String>,
    /// 排到指定兄弟块之前
    before: Option<String>,
}

#[derive(Deserialize)]
struct UpdateBlockContentParams {
    doc_id: String,
    block_id: String,
    content: String,
}

/// 组合更新参数（convert / 结构变更用）：三者皆可选，按存在性应用
#[derive(Deserialize)]
struct UpdateBlockParams {
    doc_id: String,
    block_id: String,
    block_type: Option<String>,
    content: Option<String>,
    #[serde(default)]
    properties: Option<BlockProperties>,
}

#[derive(Deserialize)]
struct MoveBlockParams {
    doc_id: String,
    block_id: String,
    /// 排到指定兄弟块之后（优先级最高）
    after: Option<String>,
    /// 排到指定兄弟块之前
    before: Option<String>,
    /// 列表缩进级别（可选；重排的同时调整缩进）
    indent: Option<u32>,
}

#[derive(Deserialize)]
struct BlockIdParams {
    doc_id: String,
    block_id: String,
}

#[derive(Deserialize)]
struct ReplaceBlocksParams {
    doc_id: String,
    blocks: Vec<Block>,
}

// ─── documents 分发 ──────────────────────────────────────────────

/// documents.<method> 的 handler 入口（dispatch 已剥掉 documents. 前缀）。
pub(super) async fn handle_document(
    method: &str,
    params: &Value,
    state: &WsState,
) -> Result<Value, AppError> {
    let store = &state.store;
    match method {
        wem_protocol::rpc::methods::DOCUMENTS_LIST => to_value(json!({ "documents": store.list_all_documents()? })),
        wem_protocol::rpc::methods::DOCUMENTS_CREATE => {
            let p: CreateDocumentParams = decode(params)?;
            let doc = build_document(p);
            store.create_document(&doc)?;
            to_value(doc)
        }
        wem_protocol::rpc::methods::DOCUMENTS_GET => {
            let p: IdParams = decode(params)?;
            to_value(json!({ "document": store.get_document(&p.id)? }))
        }
        wem_protocol::rpc::methods::DOCUMENTS_RENAME => {
            let p: RenameDocumentParams = decode(params)?;
            store.rename_document(&p.id, &p.title)?;
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::DOCUMENTS_MOVE => {
            let p: MoveDocumentParams = decode(params)?;
            store.move_document(&p.id, p.parent.as_deref())?;
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::DOCUMENTS_DELETE => {
            let p: IdParams = decode(params)?;
            store.delete_document(&p.id)?;
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::BadRequest(format!(
            "未知 method: documents.{method}（METHOD_NOT_FOUND）"
        ))),
    }
}

// ─── blocks 分发 ─────────────────────────────────────────────────

/// blocks.<method> 的 handler 入口（dispatch 已剥掉 blocks. 前缀）。
pub(super) async fn handle_block(
    method: &str,
    params: &Value,
    state: &WsState,
) -> Result<Value, AppError> {
    let store = &state.store;
    match method {
        wem_protocol::rpc::methods::BLOCKS_LIST => {
            let p: DocIdParams = decode(params)?;
            to_value(json!({ "blocks": store.list_blocks(&p.doc_id)? }))
        }
        wem_protocol::rpc::methods::BLOCKS_SEARCH => {
            let p: SearchParams = decode(params)?;
            let blocks = store.search_blocks(&p.query, p.doc_id.as_deref(), p.limit.unwrap_or(DEFAULT_SEARCH_LIMIT))?;
            to_value(json!({ "blocks": blocks }))
        }
        wem_protocol::rpc::methods::BLOCKS_GET => {
            let p: BlockIdParams = decode(params)?;
            to_value(json!({ "block": store.get_block(&p.doc_id, &p.block_id)? }))
        }
        wem_protocol::rpc::methods::BLOCKS_CREATE => {
            let p: CreateBlockParams = decode(params)?;
            // 定位创建（平铺语义：after/before 重排线性位置，None = append 末尾）。
            // 校验 + 落库 + move + 回读最终 sort 都在 store 层。
            let after = p.after.clone();
            let before = p.before.clone();
            let block = build_block(p)?;
            let created = store.create_block_at(&block, after.as_deref(), before.as_deref())?;
            to_value(created)
        }
        wem_protocol::rpc::methods::BLOCKS_UPDATE_CONTENT => {
            let p: UpdateBlockContentParams = decode(params)?;
            store.update_block_content(&p.doc_id, &p.block_id, &p.content)?;
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::BLOCKS_UPDATE => {
            let p: UpdateBlockParams = decode(params)?;
            let block_type: Option<BlockType> = match &p.block_type {
                Some(bt) => Some(BlockType::from_tag(bt)
                    .ok_or_else(|| AppError::BadRequest(format!("未知 block_type {bt}")))?),
                None => None,
            };
            // 一次 commit（原子更新：type/content/properties 同时落盘）
            store.update_block(
                &p.doc_id,
                &p.block_id,
                block_type,
                p.content.as_deref(),
                p.properties.as_ref(),
            )?;
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::BLOCKS_MOVE => {
            let p: MoveBlockParams = decode(params)?;
            // 平铺语义：只重排线性位置（after/before），列表嵌套由 indent 表达
            let target = match (p.after.as_deref(), p.before.as_deref()) {
                (Some(after), _) => MoveTarget::After(after.to_string()),
                (_, Some(before)) => MoveTarget::Before(before.to_string()),
                _ => return Err(AppError::BadRequest("blocks.move 需要 after 或 before".into())),
            };
            store.move_block(&p.doc_id, &p.block_id, target)?;
            // indent 可选（重排的同时调整缩进，单独走 set_block_indent）
            if let Some(indent) = p.indent {
                store.set_block_indent(&p.doc_id, &p.block_id, indent)?;
            }
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::BLOCKS_DELETE => {
            let p: BlockIdParams = decode(params)?;
            store.delete_block(&p.doc_id, &p.block_id)?;
            to_value(json!({ "ok": true }))
        }
        wem_protocol::rpc::methods::BLOCKS_REPLACE_ALL => {
            let p: ReplaceBlocksParams = decode(params)?;
            store.replace_doc_blocks(&p.doc_id, &p.blocks)?;
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::BadRequest(format!(
            "未知 method: blocks.{method}（METHOD_NOT_FOUND）"
        ))),
    }
}

// ─── 实体构建辅助 ────────────────────────────────────────────────

fn build_block(p: CreateBlockParams) -> Result<Block, AppError> {
    let now = now_epoch_millis();
    let bt = p.block_type.as_deref().unwrap_or("paragraph");
    let block_type: BlockType = BlockType::from_tag(bt)
        .ok_or_else(|| AppError::BadRequest(format!("未知 block_type {bt}")))?;
    Ok(Block {
        block_id: p.block_id,
        block_type,
        properties: p.properties,
        content: p.content,
        ref_id: None,
        indent: p.indent,
        doc_id: p.doc_id,
        created: now.clone(),
        modified: now,
        author: "user:local".to_string(),
    })
}

/// 组装 Document（时间用 epoch millis 字符串，可比排序；author 默认 user:local）
fn build_document(p: CreateDocumentParams) -> Document {
    let now = now_epoch_millis();
    Document {
        doc_id: p.doc_id,
        title: p.title,
        icon: p.icon,
        file_ids: Vec::new(),
        tags: Vec::new(),
        parent_doc_id: p.parent,
        created: now.clone(),
        modified: now,
        author: "user:local".to_string(),
        permission: None,
    }
}

fn now_epoch_millis() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_default()
}
