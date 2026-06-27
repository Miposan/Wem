//! 系统健康检查 HTTP 处理层。
//!
//! 旧架构的 SSE 实时事件（`/documents/{id}/events`）已移除：新方案下实时同步
//! 走 Loro subscribe（CRDT 订阅，未来实现），不再用 SSE 拉取。

use axum::Json;

use wem_core::dto::ApiResponse;

/// GET /api/v1/health
pub async fn health() -> Json<ApiResponse<()>> {
    Json(ApiResponse::ok(None))
}
