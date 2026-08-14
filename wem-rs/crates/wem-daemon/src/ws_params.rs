//! WS JSON-RPC 参数类型（agent + knowledge）
//!
//! 从 ws.rs 拆出：参数 struct + 构建辅助（build_block / build_document）。

use serde::Deserialize;

use wem_core::agent::permission::ApprovalDecision;
use wem_core::agent::session::{AgentConfig, UserContext};
use wem_core::knowledge::model::{Block, BlockProperties, BlockType, Document};
use wem_core::error::AppError;

// ─── agent 参数 ────────────────────────────────────────────

#[derive(Deserialize)]
pub struct ChatParams {
    pub session_id: String,
    pub message: String,
    pub request_id: Option<String>,
}

#[derive(Deserialize)]
pub struct ResolvePermissionParams {
    pub session_id: String,
    pub decision: ApprovalDecision,
}

#[derive(Deserialize)]
pub struct SessionIdParams {
    pub session_id: String,
}

#[derive(Deserialize)]
pub struct UpdateContextParams {
    pub session_id: String,
    pub context: UserContext,
}

#[derive(Deserialize)]
pub struct SetModelParams {
    pub session_id: String,
    pub model: String,
}

#[derive(Deserialize)]
pub struct ReplaceBlocksParams {
    pub doc_id: String,
    pub blocks: Vec<Block>,
}

// ─── knowledge 参数 ────────────────────────────────────────

#[derive(Deserialize)]
pub struct CreateDocumentParams {
    /// 前端生成的稳定 ID（uuid）；后端不生成，避免引入 uuid 依赖
    pub doc_id: String,
    pub title: String,
    pub parent: Option<String>,
    pub icon: Option<String>,
}

#[derive(Deserialize)]
pub struct IdParams {
    pub id: String,
}

#[derive(Deserialize)]
pub struct RenameDocumentParams {
    pub id: String,
    pub title: String,
}

#[derive(Deserialize)]
pub struct MoveDocumentParams {
    pub id: String,
    pub parent: Option<String>,
}

#[derive(Deserialize)]
pub struct DocIdParams {
    pub doc_id: String,
}

/// 全文搜索参数（blocks.search）
#[derive(Deserialize)]
pub struct SearchParams {
    pub query: String,
    /// 限定文档（None = 跨整个知识库搜索）
    pub doc_id: Option<String>,
    /// 返回数量上限（默认 50）
    pub limit: Option<usize>,
}

#[derive(Deserialize)]
pub struct CreateBlockParams {
    pub doc_id: String,
    pub block_id: String,
    pub block_type: Option<String>,
    pub content: Option<String>,
    /// 类型相关属性（heading.level / code_block.language / list.ordered / ...）
    #[serde(default)]
    pub properties: BlockProperties,
    /// 列表缩进级别（Markdown 语义；非列表块为 0）
    #[serde(default)]
    pub indent: u32,
    /// 排到指定兄弟块之后（优先级高于 before）
    pub after: Option<String>,
    /// 排到指定兄弟块之前
    pub before: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateBlockContentParams {
    pub doc_id: String,
    pub block_id: String,
    pub content: String,
}

/// 组合更新参数（convert / 结构变更用）：三者皆可选，按存在性应用
#[derive(Deserialize)]
pub struct UpdateBlockParams {
    pub doc_id: String,
    pub block_id: String,
    pub block_type: Option<String>,
    pub content: Option<String>,
    #[serde(default)]
    pub properties: Option<BlockProperties>,
}

#[derive(Deserialize)]
pub struct MoveBlockParams {
    pub doc_id: String,
    pub block_id: String,
    /// 排到指定兄弟块之后（优先级最高）
    pub after: Option<String>,
    /// 排到指定兄弟块之前
    pub before: Option<String>,
    /// 列表缩进级别（可选；重排的同时调整缩进）
    pub indent: Option<u32>,
}

#[derive(Deserialize)]
pub struct BlockIdParams {
    pub doc_id: String,
    pub block_id: String,
}

// ─── 构建辅助 ──────────────────────────────────────────────

pub fn build_block(p: CreateBlockParams) -> Result<Block, AppError> {
    let now = now_epoch_millis();
    let bt = p.block_type.as_deref().unwrap_or("paragraph");
    let block_type: BlockType = serde_json::from_str(&format!("\"{bt}\""))
        .map_err(|e| AppError::BadRequest(format!("未知 block_type {bt}: {e}")))?;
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
pub fn build_document(p: CreateDocumentParams) -> Document {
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

/// CreateSessionReq → AgentConfig（ws.rs 的 agent.sessions.create 用）
pub fn build_config(r: crate::agent_handler::CreateSessionReq) -> AgentConfig {
    let mut c = AgentConfig::default();
    if let Some(m) = r.model { c.model = m; }
    if let Some(t) = r.temperature { c.temperature = t; }
    if let Some(ctx) = r.max_context_tokens { c.max_context_tokens = Some(ctx); }
    if let Some(p) = r.system_prompt { c.system_prompt_override = if p.is_empty() { None } else { Some(p) }; }
    if let Some(d) = r.working_dir { c.working_dir = std::path::PathBuf::from(d); }
    if let Some(t) = r.allowed_tools { c.allowed_tools = t; }
    c
}

fn now_epoch_millis() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_default()
}
