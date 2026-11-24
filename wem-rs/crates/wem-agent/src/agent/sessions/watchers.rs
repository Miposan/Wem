//! 会话域的子 Agent 空闲监听循环
//!
//! 后台任务通知由 Session 自己消费；这里只保留需要扫描全部会话的空闲回收。

use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;

use super::session::Session;

/// 后台维护任务入口。当前只有子 Agent 空闲回收，后续定时压缩/清理也归这里。
pub struct MaintenanceScheduler {
    sessions: Arc<DashMap<String, Arc<Session>>>,
    idle_timeout_secs: Arc<std::sync::RwLock<u64>>,
}

impl MaintenanceScheduler {
    pub fn new(
        sessions: Arc<DashMap<String, Arc<Session>>>,
        idle_timeout_secs: Arc<std::sync::RwLock<u64>>,
    ) -> Self {
        Self {
            sessions,
            idle_timeout_secs,
        }
    }

    pub fn spawn(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(watch_sub_agent_idle(self.sessions, self.idle_timeout_secs))
    }
}

/// 子 agent 空闲休眠循环：周期扫描全部会话的成员表（Idle 且超时 → 真休眠）。
/// 扫描周期取超时 1/3（下限 30s、上限 300s）——换出是低频维护，
/// 不需要高精度
pub async fn watch_sub_agent_idle(
    sessions: Arc<DashMap<String, Arc<Session>>>,
    idle_timeout_secs: Arc<std::sync::RwLock<u64>>,
) {
    loop {
        let timeout = *idle_timeout_secs.read().unwrap_or_else(|e| e.into_inner());
        let scan = (timeout / 3).clamp(30, 300);
        tokio::time::sleep(Duration::from_secs(scan)).await;
        let timeout_dur = Duration::from_secs(timeout);
        // 先收集句柄再逐个 await：在 DashMap 迭代（分片读锁）里跨 await，
        // 会让该分片上的会话装载 / 销毁全程排队
        let handles: Vec<Arc<Session>> = sessions.iter().map(|e| e.value().clone()).collect();
        for session in handles {
            session.hibernate_idle_sub_agents(timeout_dur).await;
        }
    }
}
