//! 搜索 HTTP Handler

use axum::extract::State;
use axum::Json;
use serde::Deserialize;

use wem_core::dto::ApiResponse;
use crate::blocking;
use wem_core::error::AppError;
use wem_core::block_system::service::search;
use wem_core::repo::Db;

#[derive(Debug, Deserialize)]
pub struct SearchReq {
    pub query: String,
}

pub async fn search_documents(
    State(db): State<Db>,
    Json(req): Json<SearchReq>,
) -> Result<Json<ApiResponse<Vec<search::SearchResult>>>, AppError> {
    let query = req.query;
    blocking(move || search::search(&db, &query)).await
}

pub async fn rebuild_search_index(
    State(db): State<Db>,
) -> Result<Json<ApiResponse<()>>, AppError> {
    blocking(move || search::rebuild_index(&db)).await
}
