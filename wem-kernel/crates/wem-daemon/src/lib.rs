//! Wem Daemon — HTTP 适配层
//!
//! 将 wem-core 的能力暴露为 HTTP API（agent + settings + knowledge 同步网关）。
//! 依赖 wem-core（纯逻辑）+ axum（HTTP）。本 crate 不含业务逻辑。
//! `ApiResponse` 是 HTTP 响应包装，属 daemon（core 是纯逻辑，无 HTTP 概念）。

mod agent_handler;
mod jsonrpc;
mod knowledge_sync;
pub mod ws;
pub mod server;
mod settings;
mod dto;

pub use server::build_app;
pub use agent_handler::{AgentConfigInfo, AgentState};
pub use dto::ApiResponse;

/// Handler 辅助：把同步闭包丢到 spawn_blocking，结果包装成 `ApiResponse` JSON。
pub async fn blocking<F, T>(
    f: F,
) -> Result<axum::Json<crate::dto::ApiResponse<T>>, wem_core::error::AppError>
where
    F: FnOnce() -> Result<T, wem_core::error::AppError> + Send + 'static,
    T: Send + serde::Serialize + 'static,
{
    let result = tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| wem_core::error::AppError::Internal(format!("任务执行失败: {}", e)))??;
    Ok(axum::Json(crate::dto::ApiResponse::ok(Some(result))))
}
