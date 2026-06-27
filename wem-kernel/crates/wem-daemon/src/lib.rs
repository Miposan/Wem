//! Wem Daemon — HTTP 适配层
//!
//! 将 wem-core 的能力暴露为 HTTP API（knowledge + agent + settings）。
//! 依赖 wem-core（纯逻辑）+ axum（HTTP）。本 crate 不含业务逻辑。

mod agent_handler;
mod asset_store;
mod knowledge_handler;
mod jsonrpc;
pub mod ws;
pub mod server;
mod settings;

pub use server::build_app;
pub use agent_handler::{AgentConfigInfo, AgentState};

/// Handler 辅助：把同步闭包丢到 spawn_blocking，结果包装成 `ApiResponse` JSON。
///
/// （原 `wem_core::dto::blocking`，因依赖 axum，随 HTTP 层迁入 daemon。）
pub async fn blocking<F, T>(
    f: F,
) -> Result<axum::Json<wem_core::dto::ApiResponse<T>>, wem_core::error::AppError>
where
    F: FnOnce() -> Result<T, wem_core::error::AppError> + Send + 'static,
    T: Send + serde::Serialize + 'static,
{
    let result = tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| wem_core::error::AppError::Internal(format!("任务执行失败: {}", e)))??;
    Ok(axum::Json(wem_core::dto::ApiResponse::ok(Some(result))))
}
