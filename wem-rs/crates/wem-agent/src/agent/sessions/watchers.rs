//! 会话域的后台维护循环
//!
//! 后台任务通知由 Session 自己消费；这里只放需要扫描全部会话的两件闲置回收：
//! 会话闲置卸载（通道停泊）与子 Agent 空闲休眠。

use std::sync::Arc;
use std::time::Duration;

use super::registry::SessionRegistry;

/// 后台维护任务入口。当前只有闲置回收，后续定时压缩/清理也归这里。
pub struct MaintenanceScheduler {
    sessions: Arc<SessionRegistry>,
}

impl MaintenanceScheduler {
    pub fn new(sessions: Arc<SessionRegistry>) -> Self {
        Self { sessions }
    }

    pub fn spawn(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(maintain_sessions(self.sessions))
    }
}

/// 扫描周期：空闲超时的 1/3，夹在 30 秒到 300 秒之间——换出是低频维护，
/// 不需要高精度。下限防的是超时配得极小时循环空转，上限防的是超时配得极大时
/// 闲置的会话迟到太久才被换出
pub(crate) fn scan_period(idle: Duration) -> Duration {
    Duration::from_secs((idle.as_secs() / 3).clamp(30, 300))
}

/// 一轮闲置回收：整体闲置超时的会话先卸载（通道停泊），还驻留的再看子 Agent
/// 有没有空闲超时的（休眠只放 runtime）。返回这一轮换出内存的会话数
pub(crate) async fn maintenance_round(sessions: &SessionRegistry, idle: Duration) -> usize {
    let unloaded = sessions.unload_idle_sessions(idle).await;
    // 先收集句柄再逐个 await：在 DashMap 迭代（分片读锁）里跨 await，
    // 会让该分片上的会话装载 / 销毁全程排队
    let handles: Vec<_> = sessions
        .sessions_map()
        .iter()
        .map(|entry| entry.value().clone())
        .collect();
    for session in handles {
        session.hibernate_idle_sub_agents(idle).await;
    }
    unloaded
}

/// 闲置回收循环：隔一个扫描周期跑一轮
pub async fn maintain_sessions(sessions: Arc<SessionRegistry>) {
    loop {
        let idle = sessions.idle_timeout();
        tokio::time::sleep(scan_period(idle)).await;
        maintenance_round(&sessions, idle).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use crate::agent::hook::HookEngine;
    use crate::agent::runtime::AgentRunState;
    use crate::agent::runtime::config::AgentConfig;
    use crate::agent::sessions::registry::{SessionRegistry, SessionRegistryConfig};
    use crate::agent::tools::ToolRegistry;
    use wem_agent_core::model::ModelRegistry;

    fn hub(idle_timeout_secs: u64) -> Arc<SessionRegistry> {
        Arc::new(SessionRegistry::with_db(
            crate::repo::init_memory_db(),
            SessionRegistryConfig {
                idle_timeout_secs,
                ..Default::default()
            },
            ModelRegistry::empty(),
            ToolRegistry::new(),
            HookEngine::new(Vec::new()),
        ))
    }

    fn new_session(hub: &SessionRegistry) -> String {
        hub.create_session(AgentConfig::default())
            .expect("create session")
    }

    /// 扫描周期跟着空闲超时走，但夹在 30 秒到 5 分钟之间
    #[test]
    fn scan_period_follows_the_timeout_within_the_cadence_bounds() {
        assert_eq!(super::scan_period(Duration::ZERO), Duration::from_secs(30));
        assert_eq!(
            super::scan_period(Duration::from_secs(300)),
            Duration::from_secs(100)
        );
        assert_eq!(
            super::scan_period(Duration::from_secs(3600)),
            Duration::from_secs(300)
        );
    }

    /// 一轮回收只换出「闲置满、且没有活」的会话：运行中的和闲置未满的原样留着
    #[tokio::test]
    async fn a_round_unloads_only_the_sessions_that_are_idle_and_free() {
        let hub = hub(0);
        let idle = new_session(&hub);
        let busy = new_session(&hub);
        hub.get_session(&busy)
            .unwrap()
            .runtime()
            .lock()
            .await
            .set_state(AgentRunState::Running);

        assert_eq!(super::maintenance_round(&hub, Duration::ZERO).await, 1);
        assert!(hub.get_session(&idle).is_none(), "闲置的换出内存");
        assert!(hub.get_session(&busy).is_some(), "运行中的不动");

        hub.get_session(&busy)
            .unwrap()
            .runtime()
            .lock()
            .await
            .set_state(AgentRunState::Idle);
        assert_eq!(
            super::maintenance_round(&hub, Duration::from_secs(3600)).await,
            0,
            "闲置未满一小时：不卸载"
        );
        assert!(hub.get_session(&busy).is_some());
        assert_eq!(super::maintenance_round(&hub, Duration::ZERO).await, 1);
        assert!(hub.get_session(&busy).is_none());
    }
}
