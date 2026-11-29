//! axum 路由与应用装配：health、assets、/ws 升级，外加 daemon 服务的启动与退休。

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use dashmap::DashMap;

use super::{WsSink, WsState, spawn_knowledge_broadcaster, ws_handler};
use crate::config::settings;
use crate::init::DaemonContext;
use crate::knowledge::{Knowledge, UseCaseError};
use crate::process::retirement::retirement_watchdog;

/// 构建 Axum 应用（路由 + 状态 + 中间件）。connections 由 run_server 创建
/// 传入（知识库变更广播 + ws_handler 共享）。
pub(crate) fn build_app(ctx: &DaemonContext, connections: Arc<DashMap<usize, WsSink>>) -> Router {
    spawn_knowledge_broadcaster(ctx.knowledge.clone(), connections.clone());

    let ws_routes = Router::new()
        .route("/ws", get(ws_handler))
        .with_state(WsState {
            daemon: ctx.daemon_state.clone(),
            knowledge: ctx.knowledge.clone(),
            connections,
            next_conn_id: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            settings: settings::SettingsState {
                data_dir: std::path::PathBuf::from(&ctx.asset_data_root),
            },
        });

    let asset_routes = Router::new()
        .route("/assets/{workspace}/{doc_id}/{asset_id}", get(asset))
        .with_state(ctx.knowledge.clone());

    Router::new()
        .route("/api/v1/health", get(health))
        .merge(asset_routes)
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

/// GET /assets/{workspace}/{doc_id}/{asset_id} — 一个工作空间里一篇文档的一份资源，按原始字节
/// 交回去，类型用资源自己的 MIME。工作空间、文档或资源找不到回 404，包打不开回 500。
///
/// 不占工作空间的锁：编辑器里每张图都来这里取一次，不该排在一个正在改文档的人后面。
async fn asset(
    State(knowledge): State<Arc<Knowledge>>,
    Path((workspace, doc_id, asset_id)): Path<(String, String, String)>,
) -> Response {
    match knowledge.asset(&workspace, &doc_id, &asset_id) {
        Ok((mime, bytes)) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
        Err(UseCaseError::NotFound(_)) => StatusCode::NOT_FOUND.into_response(),
        Err(other) => {
            tracing::warn!(%other, "读资源失败");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// 启动 daemon 服务。生命周期由客户端驱动：无客户端连接且无活干连续
/// 宽限时长后优雅退出（见 retirement_watchdog），不独立存在
pub(crate) async fn run_server(addr: &str, ctx: DaemonContext) -> Result<(), std::io::Error> {
    // WS 连接注册表（知识库变更广播 + ws_handler 共享）
    let connections: Arc<DashMap<usize, WsSink>> = Arc::new(DashMap::new());
    let app = build_app(&ctx, connections.clone());
    println!("Wem daemon serving on {addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(retirement_watchdog(
        connections.clone(),
        ctx.daemon_state.session_manager.clone(),
        shutdown_tx,
    ));
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = shutdown_rx.await;
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一个建在临时目录里的知识库，那个目录自己就是一个工作空间，里面一篇文档带着一张图。
    /// 交回目录、知识库、工作空间的句柄、文档 ID 和资源 ID。先声明它、后声明目录的，
    /// 目录才能在监听停了之后删掉。
    async fn knowledge_with_asset() -> (tempfile::TempDir, Arc<Knowledge>, String, String, String) {
        let root = tempfile::tempdir().unwrap();
        let knowledge = Knowledge::load(&root.path().join("workspaces.json"));
        let workspace = knowledge.init(root.path()).unwrap();
        let created = knowledge
            .create_document(&workspace.id, "", "笔记")
            .unwrap();
        let doc_id = created.document.id.clone();
        let put = knowledge
            .put_asset(
                &workspace.id,
                &doc_id,
                None,
                b"\x89PNG\r\n\x1a\n\x00".to_vec(),
                None,
            )
            .unwrap();
        (root, knowledge, workspace.id, doc_id, put.asset_id)
    }

    #[tokio::test]
    async fn an_asset_is_served_with_its_mime_or_404() {
        let (_root, knowledge, workspace, doc_id, asset_id) = knowledge_with_asset().await;

        let response = asset(
            State(knowledge.clone()),
            Path((workspace.clone(), doc_id.clone(), asset_id.clone())),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png",
            "没有给 MIME，类型从内容的头几个字节认出来"
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), b"\x89PNG\r\n\x1a\n\x00");

        let missing = asset(
            State(knowledge.clone()),
            Path((workspace.clone(), doc_id.clone(), "0".repeat(32))),
        )
        .await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND, "没有这个资源");
        let odd = asset(
            State(knowledge.clone()),
            Path((workspace, doc_id, "不是资源 ID".to_string())),
        )
        .await;
        assert_eq!(
            odd.status(),
            StatusCode::NOT_FOUND,
            "ID 的形状不对也是找不到"
        );
        let closed = asset(
            State(knowledge),
            Path(("s99".to_string(), "d".to_string(), "0".repeat(32))),
        )
        .await;
        assert_eq!(
            closed.status(),
            StatusCode::NOT_FOUND,
            "工作空间没有打开也是找不到"
        );
    }
}
