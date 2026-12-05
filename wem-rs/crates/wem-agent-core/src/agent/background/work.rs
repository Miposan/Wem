//! 后台作业的钩子：循环问的只有一件事——还有没有没完的活

/// 后台任务的钩子：循环只问一件事——本 agent 名下还有没有没完的活。
/// 有就先不催回报（任务完成通知会把它唤醒），没有就按常规收尾
#[async_trait::async_trait]
pub trait BackgroundWork: Send + Sync {
    async fn has_running(&self, agent_id: &str) -> bool;

    /// 收尾前等没完的活：直到名下没有 Running 的作业，或 cancel 先到。
    /// 不等的话，会话销毁会把还在跑的作业连进程一起带走，终态永远落不下来
    async fn drain(&self, _cancel: &tokio_util::sync::CancellationToken) {}
}
