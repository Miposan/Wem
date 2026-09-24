//! 会话域的两个监听循环 — 后台任务回流 / 子 agent 空闲休眠
//!
//! 独立的普通函数，不属于任何对象：它们维护的规则分别是「后台任务的结果
//! 要回到所属会话」和「空闲太久的子 agent 要休眠」，是会话的规则；挂在
//! SessionManager 上只会因为它能查会话表——查表传句柄进来就够，不必当
//! 它的方法。daemon 启动时各开一个后台任务运行（init.rs）。

use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;

use wem_protocol::event::AgentEvent;
use wem_protocol::session::MessageSource;

use super::exec_context::ExecContext;
use super::session::Session;

/// 后台 bash 完成 → 回所属会话：广播 SystemNotice（客户端提示条）+
/// inject_and_start（注入主 agent 上下文，空闲时起新执行消化）。
/// 通知只在执行成功启动时广播一次——先广播再启动的话，会话忙时
/// 回队重试会每 500ms 重复广播同一条通知刷屏。
/// 会话不存在：通知无处可去，丢弃
pub async fn watch_background_tasks(
    sessions: Arc<DashMap<String, Arc<Session>>>,
    exec: ExecContext,
) {
    let Some(mut rx) = exec.tools.background_manager().take_receiver().await else {
        return;
    };
    while let Some(done) = rx.recv().await {
        if let Some(session) = sessions.get(&done.session_id).map(|e| e.value().clone()) {
            let _ = session.event_sender().send(AgentEvent::SystemNotice { text: done.notice.clone() });
            session.inject_and_start(&done.notice, MessageSource::System).await;
        }
    }
}

/// 子 agent 空闲休眠循环：周期扫描全部会话的成员表（Idle 且超时 → 真休眠）。
/// 扫描周期取超时 1/3（下限 30s、上限 300s）——换出是低频维护，
/// 不需要高精度
pub async fn watch_sub_agent_idle(
    sessions: Arc<DashMap<String, Arc<Session>>>,
    exec: ExecContext,
) {
    loop {
        let timeout = *exec.idle_timeout_secs.read().expect("idle_timeout_secs lock poisoned");
        let scan = (timeout / 3).clamp(30, 300);
        tokio::time::sleep(Duration::from_secs(scan)).await;
        let timeout_dur = Duration::from_secs(timeout);
        for entry in sessions.iter() {
            entry.value().hibernate_idle_sub_agents(timeout_dur).await;
        }
    }
}
