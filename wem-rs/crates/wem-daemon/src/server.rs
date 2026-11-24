use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::DefaultBodyLimit;
use axum::routing::get;
use axum::{Json, Router};
use dashmap::DashMap;

use crate::init::DaemonContext;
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
