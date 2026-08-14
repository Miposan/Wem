//! Server — Axum HTTP 应用构建
//!
//! 组装 settings + ws(JSON-RPC) 路由。
//! agent 操作统一走 WS `/ws`（ws.rs）。knowledge 操作也走 WS。
//! Loro 多端同步网关待 feature = "loro" 启用时再注册。

use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::http::header::HeaderValue;
use axum::routing::get;
use axum::{Json, Router};
use tower_http::cors::{Any, CorsLayer};

use crate::dto::ApiResponse;
use wem_core::knowledge::storage::SqliteStore;

use crate::agent_handler::AgentState;
use crate::settings::{self, SettingsState};
use crate::ws;

pub fn build_app(
    agent_state: Arc<AgentState>,
    store: Arc<SqliteStore>,
    asset_data_root: String,
    cors_origin: &str,
) -> Router {
    let data_dir = std::path::PathBuf::from(&asset_data_root);

    let settings_routes = Router::new()
        .route("/api/v1/settings", get(settings::get_settings).put(settings::save_settings))
        .with_state(SettingsState { data_dir });

    let cors_layer = CorsLayer::new()
        .allow_origin(if cors_origin.is_empty() {
            tower_http::cors::AllowOrigin::any()
        } else {
            tower_http::cors::AllowOrigin::exact(cors_origin.parse::<HeaderValue>().unwrap())
        })
        .allow_methods(Any)
        .allow_headers(Any);

    // WS 连接注册表（store 变更广播 + ws_handler 共享）
    let connections: Arc<dashmap::DashMap<usize, ws::WsSink>> = Arc::new(dashmap::DashMap::new());
    ws::spawn_store_broadcaster(store.clone(), connections.clone());

    let ws_routes = Router::new()
        .route("/ws", get(ws::ws_handler))
        .with_state(ws::WsState {
            agent: agent_state,
            store,
            connections,
            next_conn_id: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });

    Router::new()
        .route("/api/v1/health", get(health))
        .merge(settings_routes)
        .merge(ws_routes)
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .layer(cors_layer)
}

/// GET /api/v1/health — 通用健康检查（Electron main 探活用）。
async fn health() -> Json<ApiResponse<()>> {
    Json(ApiResponse::ok(None))
}

/// 启动 daemon 服务（阻塞常驻，直到进程被终止）。
/// 由 wem-kernel 二进制的 `serve` 子命令调用。
pub async fn run_server(
    addr: &str,
    agent_state: Arc<AgentState>,
    store: Arc<SqliteStore>,
    asset_data_root: String,
    cors_origin: &str,
) -> Result<(), std::io::Error> {
    let app = build_app(agent_state, store, asset_data_root, cors_origin);
    println!("Wem daemon serving on {addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    // 阻塞：daemon 常驻直到进程被 kill，客户端断开不影响
    axum::serve(listener, app).await?;
    Ok(())
}
