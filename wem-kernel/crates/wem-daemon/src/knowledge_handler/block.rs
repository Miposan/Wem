//! Block HTTP 处理层
//!
//! 内容块操作：create / get / update / delete / move / list。
//! 全部基于 [`BlockService`]，路由前缀 `/api/v1/blocks/*`。
//! 所有操作以 `doc_id` 定位文档内容树。

use axum::{extract::State, Json};

use wem_core::knowledge::model::Block;
use wem_core::dto::request::{
    CreateBlockReq, DeleteBlockReq, GetBlockReq, ListBlocksReq, MoveBlockReq, UpdateBlockReq,
};
use wem_core::dto::ApiResponse;
use wem_core::error::AppError;

use crate::knowledge_handler::KnowledgeState;
use crate::blocking;

// 默认作者标识（后续从 session 注入真实 editor_id）
const AUTHOR: &str = "system";

/// POST /api/v1/blocks/create
///
/// 创建 block。叶子块若附带 content，创建后立即写入。
pub async fn create_block(
    State(st): State<KnowledgeState>,
    Json(req): Json<CreateBlockReq>,
) -> Result<Json<ApiResponse<Block>>, AppError> {
    blocking(move || {
        let block = st
            .block
            .create(&req.doc_id, req.block_type, req.parent_id.as_deref(), AUTHOR)?;
        if let Some(content) = &req.content {
            if !content.is_empty() {
                st.block
                    .update_content(&req.doc_id, &block.block_id, content)?;
            }
        }
        // 返回含 content 的最新 block（create 仅写入元信息，content 由后续 update）
        st.block
            .get(&req.doc_id, &block.block_id)?
            .ok_or_else(|| AppError::Internal("刚创建的 block 读取失败".into()))
    })
    .await
}

/// POST /api/v1/blocks/get
pub async fn get_block(
    State(st): State<KnowledgeState>,
    Json(req): Json<GetBlockReq>,
) -> Result<Json<ApiResponse<Block>>, AppError> {
    blocking(move || {
        st.block
            .get(&req.doc_id, &req.id)?
            .ok_or_else(|| AppError::NotFound(req.id))
    })
    .await
}

/// POST /api/v1/blocks/update
///
/// content 与 properties 至少传其一；二者均传则依次更新。
pub async fn update_block(
    State(st): State<KnowledgeState>,
    Json(req): Json<UpdateBlockReq>,
) -> Result<Json<ApiResponse<()>>, AppError> {
    blocking(move || {
        if let Some(content) = req.content {
            st.block.update_content(&req.doc_id, &req.id, &content)?;
        }
        if let Some(props) = req.properties {
            st.block.update_properties(&req.doc_id, &req.id, &props)?;
        }
        Ok(())
    })
    .await
}

/// POST /api/v1/blocks/move
///
/// 移动 block（同文档内重排 / 改嵌套；`target_parent_id` 省略 = 文档根）。
pub async fn move_block(
    State(st): State<KnowledgeState>,
    Json(req): Json<MoveBlockReq>,
) -> Result<Json<ApiResponse<()>>, AppError> {
    blocking(move || {
        st.block
            .move_block(&req.doc_id, &req.id, req.target_parent_id.as_deref())?;
        Ok(())
    })
    .await
}

/// POST /api/v1/blocks/delete
///
/// 软删（LoroTree delete；CRDT tombstone，可经 time-travel 恢复）。
pub async fn delete_block(
    State(st): State<KnowledgeState>,
    Json(req): Json<DeleteBlockReq>,
) -> Result<Json<ApiResponse<()>>, AppError> {
    blocking(move || {
        st.block.delete(&req.doc_id, &req.id)?;
        Ok(())
    })
    .await
}

/// POST /api/v1/blocks/list
///
/// 列出文档全部 block（扁平，前端按 `parent_block_id` 组装树）。
pub async fn list_blocks(
    State(st): State<KnowledgeState>,
    Json(req): Json<ListBlocksReq>,
) -> Result<Json<ApiResponse<Vec<Block>>>, AppError> {
    blocking(move || Ok(st.block.list(&req.doc_id)?)).await
}
