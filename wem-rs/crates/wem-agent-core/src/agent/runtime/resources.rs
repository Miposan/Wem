//! 跨 Agent 共享的执行资源——平台自己要用的那一半。
//!
//! 文件读取追踪与后台钩子由内核定义；产品的能力包（任务登记、后台执行……）
//! 平台不认识内容，装配方放进来、工具自己取回。由装配层创建一次，再分别
//! 注入 Session 和 AgentLoop。

use std::sync::Arc;

use crate::agent::tools::file_tracker::FileReadTracker;

/// 后台任务的钩子：循环只问一件事——本 agent 名下还有没有没完的活。
/// 有就先不催回报（任务完成通知会把它唤醒），没有就按常规收尾
#[async_trait::async_trait]
pub trait BackgroundWork: Send + Sync {
    async fn has_running(&self, agent_id: &str) -> bool;

    /// 收尾前等没完的活：直到名下没有 Running 的作业，或 cancel 先到。
    /// 不等的话，会话销毁会把还在跑的作业连进程一起带走，终态永远落不下来
    async fn drain(&self, _cancel: &tokio_util::sync::CancellationToken) {}
}

pub struct ExecutionResources {
    /// 文件读取追踪（编辑类工具的「先读后改」内容指纹校验）
    pub file_tracker: Arc<FileReadTracker>,
    /// 后台任务钩子
    pub background: Arc<dyn BackgroundWork>,
    /// 产品的能力包：平台不解释，工具自己取回（wem-agent 的 ToolCapabilities）
    pub capabilities: Arc<dyn std::any::Any + Send + Sync>,
}

impl ExecutionResources {
    pub fn new(
        file_tracker: Arc<FileReadTracker>,
        background: Arc<dyn BackgroundWork>,
        capabilities: Arc<dyn std::any::Any + Send + Sync>,
    ) -> Self {
        Self {
            file_tracker,
            background,
            capabilities,
        }
    }

    /// 测试态：没有后台任务、没有能力包
    #[cfg(test)]
    pub fn new_for_test() -> Self {
        struct NoBackground;

        #[async_trait::async_trait]
        impl BackgroundWork for NoBackground {
            async fn has_running(&self, _agent_id: &str) -> bool {
                false
            }
        }

        Self::new(
            // 纯内存：内核测试没有存储出口可给，也不该碰任何数据根
            Arc::new(FileReadTracker::new()),
            Arc::new(NoBackground),
            Arc::new(()),
        )
    }
}
