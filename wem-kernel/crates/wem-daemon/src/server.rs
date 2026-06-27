//! Server — Axum HTTP 应用构建
//!
//! 组装 knowledge + agent + asset + settings + ws 路由。
//! knowledge 路由共享 [`KnowledgeState`]（文档树服务 + 内容块服务，同一 LoroBackend）。

use std::sync::Arc;

use axum::http::header::HeaderValue;
use axum::routing::{get, post, put};
use axum::extract::DefaultBodyLimit;
use axum::Router;
use tower_http::cors::{Any, CorsLayer};

use wem_core::knowledge::service::{BlockService, DocumentService};
use wem_core::knowledge::storage::LoroBackend;
use wem_core::repo::Db;

use crate::agent_handler::{self, AgentState};
use crate::knowledge_handler::asset::{self as asset_handler, AssetState};
use crate::knowledge_handler::{self as handler, KnowledgeState};
use crate::settings::{self, SettingsState};
use crate::ws;

pub fn build_app(
    db: Db,
    backend: Arc<LoroBackend>,
    agent_state: Arc<AgentState>,
    asset_data_root: String,
    cors_origin: &str,
) -> Router {
    let data_dir = std::path::PathBuf::from(&asset_data_root);

    // knowledge 共享状态：文档树服务 + 内容块服务（共享同一 LoroBackend）
    let block_state = KnowledgeState {
        doc: Arc::new(DocumentService::new(backend.clone())),
        block: Arc::new(BlockService::new(backend.clone())),
    };

    let ws_state = ws::WsState {
        db: db.clone(),
        backend: backend.clone(),
        agent: agent_state.clone(),
    };

    let block_routes = Router::new()
        .route("/api/v1/health", get(handler::health))
        // ── documents ──
        .route("/api/v1/documents", post(handler::create_document))
        .route("/api/v1/documents/list", post(handler::list_documents))
        .route("/api/v1/documents/get", post(handler::get_document))
        .route("/api/v1/documents/rename", post(handler::rename_document))
        .route("/api/v1/documents/move", post(handler::move_document))
        .route("/api/v1/documents/delete", post(handler::delete_document))
        .route(
            "/api/v1/documents/breadcrumb",
            post(handler::get_breadcrumb),
        )
        // ── blocks ──
        .route("/api/v1/blocks/create", post(handler::create_block))
        .route("/api/v1/blocks/get", post(handler::get_block))
        .route("/api/v1/blocks/update", post(handler::update_block))
        .route("/api/v1/blocks/move", post(handler::move_block))
        .route("/api/v1/blocks/delete", post(handler::delete_block))
        .route("/api/v1/blocks/list", post(handler::list_blocks))
        .with_state(block_state);

    let agent_routes = Router::new()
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
            "/api/v1/agent/sessions/{id}/permission-mode",
            put(agent_handler::set_permission_mode),
        )
        .route(
            "/api/v1/agent/sessions/{id}/context",
            post(agent_handler::update_user_context),
        )
        .route(
            "/api/v1/agent/sessions/{id}",
            post(agent_handler::destroy_session),
        )
        .with_state(agent_state);

    let asset_state = AssetState {
        data_root: asset_data_root,
    };
    let asset_routes = asset_handler::asset_router(asset_state);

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

    let ws_routes = Router::new()
        .route("/ws", get(ws::ws_handler))
        .with_state(ws_state);

    block_routes
        .merge(agent_routes)
        .merge(asset_routes)
        .merge(settings_routes)
        .merge(ws_routes)
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .layer(cors_layer)
}
