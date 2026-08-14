//! Server — Axum HTTP 应用构建
//!
//! 组装 settings + ws(JSON-RPC) 路由。
//! agent 操作统一走 WS `/ws`（`ws` 模块）。knowledge 操作也走 WS。
//! Loro 多端同步网关待 feature = "loro" 启用时再注册。

use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::http::header::HeaderValue;
use axum::routing::get;
use axum::{Json, Router};
use dashmap::DashMap;
use tower_http::cors::{Any, CorsLayer};

use crate::init::DaemonContext;
use crate::settings::{self, SettingsState};
use crate::ws::{self, WsSink};

/// 构建 Axum 应用（路由 + 状态 + 中间件）。
pub fn build_app(ctx: &DaemonContext) -> Router {
    let data_dir = std::path::PathBuf::from(&ctx.asset_data_root);

    let settings_routes = Router::new()
        .route("/api/v1/settings", get(settings::get_settings).put(settings::save_settings))
        .with_state(SettingsState { data_dir });

    let cors_layer = CorsLayer::new()
        .allow_origin(if ctx.config.server.cors_origin.is_empty() {
            tower_http::cors::AllowOrigin::any()
        } else {
            tower_http::cors::AllowOrigin::exact(
                ctx.config.server.cors_origin.parse::<HeaderValue>().unwrap(),
            )
        })
        .allow_methods(Any)
        .allow_headers(Any);

    // WS 连接注册表（store 变更广播 + ws_handler 共享）
    let connections: Arc<DashMap<usize, WsSink>> = Arc::new(DashMap::new());
    ws::spawn_store_broadcaster(ctx.store.clone(), connections.clone());

    let ws_routes = Router::new()
        .route("/ws", get(ws::ws_handler))
        .with_state(ws::WsState {
            agent: ctx.agent_state.clone(),
            store: ctx.store.clone(),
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

/// GET /api/v1/health — 健康检查（Electron main 探活用，只看 HTTP 200）。
async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

/// 启动 daemon 服务（阻塞常驻，直到进程被终止）。
/// 由 wem-daemon 二进制入口调用。
pub async fn run_server(addr: &str, ctx: DaemonContext) -> Result<(), std::io::Error> {
    let app = build_app(&ctx);
    println!("Wem daemon serving on {addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    // 阻塞：daemon 常驻直到进程被 kill，客户端断开不影响
    axum::serve(listener, app).await?;
    Ok(())
}
