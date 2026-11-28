//! 退休：没有界面连着、又没有活干，连续空置一段时间就退出。

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::api::WsSink;

/// 退休宽限：客户端全部断开后连续空置这么久就退出。10 秒只遮重连抖动
///（TUI 崩溃的自动重连、桌面端热重载都在退避窗口内救回）；超时后客户端
/// 下次启动经 ensure_daemon 重新拉起（冷启动约 2 秒）
const RETIRE_GRACE: Duration = Duration::from_secs(10);
/// 退休检查间隔（宽限的判定粒度）
const RETIRE_TICK: Duration = Duration::from_secs(2);

/// 退休监控：WS 连接归零且没有活跃工作时才开始倒计时，连续空置到宽限
/// 时长后优雅退出。连接断开时若仍有 Agent 工作，daemon 会等到工作收束，
/// 避免在任务执行中直接结束进程。
pub(crate) async fn retirement_watchdog(
    connections: Arc<dashmap::DashMap<usize, WsSink>>,
    sessions: Arc<wem_agent::agent::SessionRegistry>,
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
