use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use dashmap::DashMap;

use crate::error::AppError;
use crate::init::DaemonContext;
use crate::knowledge::Knowledge;
use crate::settings;
use crate::ws::{self, WsSink};

/// 退休宽限：客户端全部断开后连续空置这么久就退出。10 秒只遮重连抖动
///（TUI 崩溃的自动重连、桌面端热重载都在退避窗口内救回）；超时后客户端
/// 下次启动经 ensure_daemon 重新拉起（冷启动约 2 秒）
const RETIRE_GRACE: Duration = Duration::from_secs(10);
/// 退休检查间隔（宽限的判定粒度）
const RETIRE_TICK: Duration = Duration::from_secs(2);

/// 构建 Axum 应用（路由 + 状态 + 中间件）。connections 由 run_server 创建
/// 传入（知识库变更广播 + ws_handler 共享）。
pub(crate) fn build_app(ctx: &DaemonContext, connections: Arc<DashMap<usize, WsSink>>) -> Router {
    ws::spawn_knowledge_broadcaster(ctx.knowledge.clone(), connections.clone());

    let ws_routes = Router::new()
        .route("/ws", get(ws::ws_handler))
        .with_state(ws::WsState {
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
    let Some(opened) = knowledge.opened(&workspace) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match opened.read().asset(&doc_id, &asset_id) {
        Ok(asset) => (
            [(header::CONTENT_TYPE, asset.mime().to_string())],
            asset.bytes,
        )
            .into_response(),
        Err(error) => match AppError::from(error) {
            AppError::NotFound(_) => StatusCode::NOT_FOUND.into_response(),
            other => {
                tracing::warn!(%other, "读资源失败");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        },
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

/// 退休监控：WS 连接归零且没有活跃工作时才开始倒计时，连续空置到宽限
/// 时长后优雅退出。连接断开时若仍有 Agent 工作，daemon 会等到工作收束，
/// 避免在任务执行中直接结束进程。
async fn retirement_watchdog(
    connections: Arc<DashMap<usize, WsSink>>,
    sessions: Arc<wem_agent::agent::SessionManager>,
    shutdown: tokio::sync::oneshot::Sender<()>,
) {
    let mut clock = RetirementClock::new(RETIRE_GRACE);
    let mut tick = tokio::time::interval(RETIRE_TICK);
    loop {
        tick.tick().await;
        let idle = connections.is_empty() && !sessions.has_active_work().await;
        if clock.observe(idle, Instant::now()) {
            // 退休即进程退出：先把仍在跑的后台任务写成一条历史说明，
            // 否则模型下一轮只看到 interrupted 状态位，不知道任务为什么没了
            let noted = sessions.note_interrupted_tasks();
            if noted > 0 {
                tracing::info!("退休前已为 {noted} 个进行中的后台任务留下中断说明");
            }
            tracing::info!("无客户端连接超过 {}s，daemon 退休", RETIRE_GRACE.as_secs());
            let _ = shutdown.send(());
            return;
        }
    }
}

/// 退休计时器：连续空置判定（纯状态，可单测）。中途任一时刻非空置即重置
struct RetirementClock {
    idle_since: Option<Instant>,
    grace: Duration,
}

impl RetirementClock {
    fn new(grace: Duration) -> Self {
        Self {
            idle_since: None,
            grace,
        }
    }

    /// 喂入当前是否空置；返回是否达到退休条件
    fn observe(&mut self, idle: bool, now: Instant) -> bool {
        if !idle {
            self.idle_since = None;
            return false;
        }
        let since = *self.idle_since.get_or_insert(now);
        now.duration_since(since) >= self.grace
    }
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
        let opened = knowledge.opened(&workspace.id).unwrap();
        let created = opened
            .edit(|workspace| workspace.create("", "笔记"))
            .unwrap();
        let doc_id = created.document.id.clone();
        let put = knowledge
            .opened(&workspace.id)
            .unwrap()
            .edit(|workspace| {
                workspace.put_asset(&doc_id, None, b"\x89PNG\r\n\x1a\n\x00".to_vec(), None)
            })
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

    /// 连续空置才退休：中途忙碌重置计时；到点触发
    #[test]
    fn clock_requires_continuous_idle() {
        let grace = Duration::from_secs(60);
        let mut c = RetirementClock::new(grace);
        let t0 = Instant::now();
        assert!(!c.observe(true, t0));
        assert!(!c.observe(true, t0 + Duration::from_secs(59)));
        // 中途有过活动：计时重置
        assert!(!c.observe(false, t0 + Duration::from_secs(59)));
        assert!(!c.observe(true, t0 + Duration::from_secs(60)));
        assert!(c.observe(true, t0 + Duration::from_secs(120)));
    }
}
