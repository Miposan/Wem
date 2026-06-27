//! Document HTTP 处理层
//!
//! 文档树操作：list / get（含内容块）/ create / rename / move / delete / breadcrumb。
//! 全部基于 [`DocumentService`] / [`BlockService`]，路由前缀 `/api/v1/documents/*`。
//!
//! 新方案下文档内容 = 文档元信息（Document）+ 扁平 block 列表（Vec<Block>），
//! 前端按 `parent_block_id` 自行组装渲染树（见 [`DocumentContentResult`]）。

use axum::{extract::State, Json};

use wem_core::knowledge::model::Document;
use wem_core::dto::request::{
    CreateDocumentReq, DeleteDocumentReq, GetDocumentReq, ListChildrenReq, MoveDocumentReq,
    RenameDocumentReq,
};
use wem_core::dto::response::{BreadcrumbResult, DocumentContentResult};
use wem_core::dto::ApiResponse;
use wem_core::error::AppError;

use crate::knowledge_handler::KnowledgeState;
use crate::blocking;

// 默认作者标识（后续从 session 注入真实 editor_id）
const AUTHOR: &str = "system";

/// POST /api/v1/documents/list
///
/// 列出子文档。`parent_id` 省略时列 workspace 根级文档（侧边栏顶层）。
pub async fn list_documents(
    State(st): State<KnowledgeState>,
    Json(req): Json<ListChildrenReq>,
) -> Result<Json<ApiResponse<Vec<Document>>>, AppError> {
    blocking(move || Ok(st.doc.list_children(req.parent_id.as_deref())?)).await
}

/// POST /api/v1/documents/get
///
/// 取文档内容：元信息 + 全部 block（扁平，前端组装树）。
pub async fn get_document(
    State(st): State<KnowledgeState>,
    Json(req): Json<GetDocumentReq>,
) -> Result<Json<ApiResponse<DocumentContentResult>>, AppError> {
    blocking(move || {
        let document = st
            .doc
            .get(&req.id)?
            .ok_or_else(|| AppError::NotFound(req.id.clone()))?;
        let blocks = st.block.list(&req.id)?;
        Ok(DocumentContentResult { document, blocks })
    })
    .await
}

/// POST /api/v1/documents
///
/// 创建文档（可指定父文档与 icon）。
pub async fn create_document(
    State(st): State<KnowledgeState>,
    Json(req): Json<CreateDocumentReq>,
) -> Result<Json<ApiResponse<Document>>, AppError> {
    if req.title.trim().is_empty() {
        return Err(AppError::BadRequest("title 不能为空".into()));
    }
    blocking(move || {
        Ok(st.doc.create(
            &req.title,
            req.parent_id.as_deref(),
            req.icon.as_deref(),
            AUTHOR,
        )?)
    })
    .await
}

/// POST /api/v1/documents/rename
pub async fn rename_document(
    State(st): State<KnowledgeState>,
    Json(req): Json<RenameDocumentReq>,
) -> Result<Json<ApiResponse<()>>, AppError> {
    if req.title.trim().is_empty() {
        return Err(AppError::BadRequest("title 不能为空".into()));
    }
    blocking(move || {
        st.doc.rename(&req.id, &req.title)?;
        Ok(())
    })
    .await
}

/// POST /api/v1/documents/move
///
/// 将文档移到新父文档下（CRDT 安全；`target_parent_id` 省略 = 移到根）。
pub async fn move_document(
    State(st): State<KnowledgeState>,
    Json(req): Json<MoveDocumentReq>,
) -> Result<Json<ApiResponse<()>>, AppError> {
    blocking(move || {
        st.doc.move_to(&req.id, req.target_parent_id.as_deref())?;
        Ok(())
    })
    .await
}

/// POST /api/v1/documents/delete
///
/// 软删文档（LoroTree delete；CRDT tombstone，可经 time-travel 恢复）。
pub async fn delete_document(
    State(st): State<KnowledgeState>,
    Json(req): Json<DeleteDocumentReq>,
) -> Result<Json<ApiResponse<()>>, AppError> {
    blocking(move || {
        st.doc.delete(&req.id)?;
        Ok(())
    })
    .await
}

/// POST /api/v1/documents/breadcrumb
///
/// 面包屑（祖先链）：根在前，当前文档在末尾。
pub async fn get_breadcrumb(
    State(st): State<KnowledgeState>,
    Json(req): Json<GetDocumentReq>,
) -> Result<Json<ApiResponse<BreadcrumbResult>>, AppError> {
    blocking(move || {
        let items = st.doc.breadcrumb(&req.id)?;
        Ok(BreadcrumbResult { items })
    })
    .await
}
