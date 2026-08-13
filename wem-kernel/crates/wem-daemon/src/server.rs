//! Server — Axum HTTP 应用构建
//!
//! 组装 agent + settings + knowledge sync + ws(JSON-RPC) 路由。
//! knowledge 主存储为 SQLite（SqliteStore），Loro 多端同步为可选插件。

use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::http::header::HeaderValue;
use axum::routing::{get, post};
use axum::{Json, Router};
use tower_http::cors::{Any, CorsLayer};

use crate::dto::ApiResponse;
use wem_core::knowledge::storage::{LoroBackend, SqliteStore};

use crate::agent_handler::{self, AgentState};
use crate::knowledge_sync::{self, KnowledgeSyncState};
use crate::settings::{self, SettingsState};
use crate::ws;

pub fn build_app(
    agent_state: Arc<AgentState>,
    store: Arc<SqliteStore>,
    sync_backend: Option<Arc<LoroBackend>>,
    asset_data_root: String,
    cors_origin: &str,
) -> Router {
    let data_dir = std::path::PathBuf::from(&asset_data_root);

    let agent_routes = Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/agent/health", get(agent_handler::health))
        .route("/api/v1/agent/config", get(agent_handler::get_config))
        .route("/api/v1/agent/sessions", post(agent_handler::create_session))
        .route("/api/v1/agent/sessions/list", post(agent_handler::list_sessions))
        .route("/api/v1/agent/sessions/{id}/chat", post(agent_handler::chat))
        .route("/api/v1/agent/sessions/{id}/events", get(agent_handler::events))
        .route(
            "/api/v1/agent/sessions/{id}/abort",
            post(agent_handler::abort_session),
        )
        .route(
            "/api/v1/agent/sessions/{id}/permission",
            post(agent_handler::resolve_permission),
        )
        .route(
            "/api/v1/agent/sessions/{id}/context",
            post(agent_handler::update_user_context),
        )
        .route(
            "/api/v1/agent/sessions/{id}",
            post(agent_handler::destroy_session),
        )
        .with_state(agent_state.clone());

    // knowledge 同步网关：Loro 多端协同（可选，None = 单机模式不注册）
    let knowledge_routes = if let Some(ref sync_backend) = sync_backend {
        Router::new()
            .route(
                "/api/v1/knowledge/snapshot/{doc_id}",
                get(knowledge_sync::snapshot),
            )
            .route("/api/v1/knowledge/sync", get(knowledge_sync::sync))
            .with_state(KnowledgeSyncState::new(sync_backend.clone()))
    } else {
        Router::new()
    };

    let settings_routes = Router::new()
        .route(
            "/api/v1/settings",
            get(settings::get_settings).put(settings::save_settings),
        )
        .with_state(SettingsState { data_dir });

    let cors_layer = CorsLayer::new()
        .allow_origin(if cors_origin.is_empty() {
            tower_http::cors::AllowOrigin::any()
        } else {
            tower_http::cors::AllowOrigin::exact(cors_origin.parse::<HeaderValue>().unwrap())
        })
        .allow_methods(Any)
        .allow_headers(Any);

    // WS 连接注册表：store 变更广播器 + ws_handler 共享
    let connections: std::sync::Arc<dashmap::DashMap<usize, ws::WsSink>> =
        std::sync::Arc::new(dashmap::DashMap::new());
    // store 变更 → 广播给所有 WS 连接（人经 RPC / agent 经 doc_* 工具统一走这里）
    ws::spawn_store_broadcaster(store.clone(), connections.clone());

    let ws_routes = Router::new()
        .route("/ws", get(ws::ws_handler))
        .with_state(ws::WsState {
            agent: agent_state,
            store,
            sync: sync_backend,
            connections,
            next_conn_id: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });

    Router::new()
        .merge(agent_routes)
        .merge(knowledge_routes)
        .merge(settings_routes)
        .merge(ws_routes)
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .layer(cors_layer)
}

/// GET /api/v1/health — 通用健康检查。
async fn health() -> Json<ApiResponse<()>> {
    Json(ApiResponse::ok(None))
}
