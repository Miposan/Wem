use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::routing::get;
use axum::{Json, Router};
use dashmap::DashMap;

use crate::init::DaemonContext;
use crate::settings;
use crate::ws::{self, WsSink};

/// 构建 Axum 应用（路由 + 状态 + 中间件）。connections 由 run_server 创建
/// 传入（store 变更广播 + ws_handler 共享）。
pub fn build_app(ctx: &DaemonContext, connections: Arc<DashMap<usize, WsSink>>) -> Router {
    let token = Arc::new(ctx.token.clone());

    ws::spawn_store_broadcaster(ctx.store.clone(), connections.clone());

    let ws_routes = Router::new()
        .route("/ws", get(ws::ws_handler))
        .with_state(ws::WsState {
            agent: ctx.agent_state.clone(),
            store: ctx.store.clone(),
            connections,
            next_conn_id: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            token,
            settings: settings::SettingsState {
                data_dir: std::path::PathBuf::from(&ctx.asset_data_root),
            },
        });

    Router::new()
        .route("/api/v1/health", get(health))
        .merge(ws_routes)
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
}

/// GET /api/v1/health — 健康检查（Electron main 探活用；version 供客户端
/// 对比自己编译的版本——不一致说明连上了没重启的旧 daemon）。
async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "version": wem_protocol::GIT_VERSION,
    }))
}

/// 启动 daemon 服务。常驻直到进程被 kill——生命周期只由人的动作决定
/// （拉起它的客户端退出时负责收走，或用户 taskkill；不做自动退休）。
pub async fn run_server(addr: &str, ctx: DaemonContext) -> Result<(), std::io::Error> {
    // WS 连接注册表（store 变更广播 + ws_handler 共享）
    let connections: Arc<DashMap<usize, WsSink>> = Arc::new(DashMap::new());
    let app = build_app(&ctx, connections.clone());
    println!("Wem daemon serving on {addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
