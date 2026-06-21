//! 标签 HTTP Handler

use axum::extract::State;
use axum::Json;
use serde::Deserialize;

use wem_core::dto::ApiResponse;
use crate::blocking;
use wem_core::error::AppError;
use wem_core::block_system::service::tags;
use wem_core::repo::Db;

#[derive(Debug, Deserialize)]
pub struct TagDocsReq {
    pub tag: String,
}

pub async fn list_tags(
    State(db): State<Db>,
) -> Result<Json<ApiResponse<Vec<tags::TagInfo>>>, AppError> {
    blocking(move || tags::list_tags(&db)).await
}

pub async fn get_documents_by_tag(
    State(db): State<Db>,
    Json(req): Json<TagDocsReq>,
) -> Result<Json<ApiResponse<Vec<tags::TagDoc>>>, AppError> {
    let tag = req.tag;
    blocking(move || tags::get_documents_by_tag(&db, &tag)).await
}
