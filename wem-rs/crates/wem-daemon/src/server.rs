//! Server — Axum HTTP 应用构建
//!
//! 组装 settings + ws(JSON-RPC) 路由。
//! agent 操作统一走 WS /ws（ws 模块）。knowledge 操作也走 WS。
//! Loro 多端同步网关待 feature = "loro" 启用时再注册。

use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::http::header::HeaderValue;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use dashmap::DashMap;
use tower_http::cors::{Any, CorsLayer};

use crate::init::DaemonContext;
use crate::settings::{self, SettingsState};
use crate::ws::{self, WsSink};

/// HTTP 接口校验用的钥匙状态（settings 等非 health 路由）
#[derive(Clone)]
struct TokenState {
    token: Arc<String>,
}

/// 构建 Axum 应用（路由 + 状态 + 中间件）。connections 由 run_server 创建
/// 传入（退休监控也要看它——活跃连接数就是客户端计数）。
pub fn build_app(ctx: &DaemonContext, connections: Arc<DashMap<usize, WsSink>>) -> Router {
    let data_dir = std::path::PathBuf::from(&ctx.asset_data_root);
    let token = Arc::new(ctx.token.clone());

    let settings_routes = Router::new()
        .route("/api/v1/settings", get(settings::get_settings).put(settings::save_settings))
        .with_state(SettingsState { data_dir })
        .layer(middleware::from_fn_with_state(
            TokenState { token: token.clone() },
            require_token,
        ));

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

    ws::spawn_store_broadcaster(ctx.store.clone(), connections.clone());

    let ws_routes = Router::new()
        .route("/ws", get(ws::ws_handler))
        .with_state(ws::WsState {
            agent: ctx.agent_state.clone(),
            store: ctx.store.clone(),
            connections,
            next_conn_id: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            token,
        });

    Router::new()
        .route("/api/v1/health", get(health))
        .merge(settings_routes)
        .merge(ws_routes)
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .layer(cors_layer)
}

/// GET /api/v1/health — 健康检查（Electron main 探活用；version 供客户端
/// 对比自己编译的版本——不一致说明连上了没重启的旧 daemon）。
async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "version": wem_protocol::GIT_VERSION,
    }))
}

/// 非.health 的 HTTP 接口统一钥匙校验（Authorization: Bearer <钥匙>）。
/// health 豁免：探活发生在拿到钥匙之前，且它只回状态和版本，无敏感数据。
async fn require_token(
    axum::extract::State(state): axum::extract::State<TokenState>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let ok = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|t| wem_protocol::auth::token_matches(t, &state.token))
        .unwrap_or(false);
    if ok {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

/// 启动 daemon 服务。手动启动（managed=false）常驻直到进程被 kill；
/// 被前端拉起（managed=true）时启用退休监控——客户端全断且空闲满宽限期
/// 后优雅退出，不留孤儿进程。
pub async fn run_server(addr: &str, ctx: DaemonContext, managed: bool) -> Result<(), std::io::Error> {
    // WS 连接注册表（store 变更广播 + ws_handler 共享 + 退休监控的客户端计数）
    let connections: Arc<DashMap<usize, WsSink>> = Arc::new(DashMap::new());
    let app = build_app(&ctx, connections.clone());
    println!("Wem daemon serving on {addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    if !managed {
        // 阻塞：daemon 常驻直到进程被 kill，客户端断开不影响
        axum::serve(listener, app).await?;
        return Ok(());
    }
    // managed：退休监控触发 watch 通道 → axum 优雅关停（在途请求处理完）
    let (retire_tx, mut retire_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(retire_when_idle(
        connections,
        ctx.agent_state.runtime.clone(),
        retire_tx,
    ));
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = retire_rx.changed().await;
            println!("正在退出：客户端全断且空闲满 60 秒（--managed）");
        })
        .await?;
    Ok(())
}

// ─── 退休监控（--managed）────────────────────────────────────

/// 客户端全断后自动退出：连接归零且没有任何回复在进行中，连续
/// RETIRE_AFTER 无人回连就触发关停。连接断开是操作系统保证可见的信号，
/// 客户端正常退出、崩溃、被杀全覆盖，不需要客户端配合通知。
/// 宽限期挡住正常重启的间隙（TUI 关了再开、桌面端热重载）。
async fn retire_when_idle(
    connections: Arc<DashMap<usize, WsSink>>,
    hub: std::sync::Arc<wem_core::agent::hub::AgentHub>,
    shutdown: tokio::sync::watch::Sender<bool>,
) {
    const RETIRE_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
    let mut idle_since: Option<std::time::Instant> = None;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if !connections.is_empty() || hub.has_active_work() {
            idle_since = None;
            continue;
        }
        let started = match idle_since {
            None => {
                tracing::info!("客户端已全部断开，60 秒内无人回连将自动退出");
                idle_since = Some(std::time::Instant::now());
                continue;
            }
            Some(t) => t,
        };
        if started.elapsed() >= RETIRE_AFTER {
            tracing::info!("持续 60 秒无客户端且无进行中的回复，自动退出");
            let _ = shutdown.send(true);
            return;
        }
    }
}
