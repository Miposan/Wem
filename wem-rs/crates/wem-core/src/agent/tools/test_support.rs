//! 工具域测试共用设施（仅测试编译）
//!
//! 最小 ToolContext 的构造只此一份——各工具测试不必各自复制，
//! 复制出来的会随 ToolContext 字段演进各自腐烂。

use std::sync::Arc;

use super::{ToolContext, ToolEnv, ToolIdent, ToolResources};
use crate::agent::exec::ExecManager;
use crate::agent::tools::file_tracker::FileReadTracker;
use crate::knowledge::storage::SqliteStore;

/// 构造最小 ToolContext：独立的任务登记表与文件追踪器；
/// progress 通道丢弃接收端（工具向无人听的通道 emit 是安全空操作）
pub(super) fn test_ctx(
    working_dir: &std::path::Path,
    store: Option<Arc<SqliteStore>>,
) -> ToolContext {
    let (progress, _) = tokio::sync::broadcast::channel(1);
    let task_reg = Arc::new(crate::agent::tasks::TaskRegistry::new());
    ToolContext {
        ident: ToolIdent {
            call_id: "test-call".to_string(),
            session_id: "test".to_string(),
            agent_id: "main".to_string(),
        },
        env: ToolEnv {
            working_dir: working_dir.to_path_buf(),
            cancel: tokio_util::sync::CancellationToken::new(),
            session_cancel: tokio_util::sync::CancellationToken::new(),
            context_used: 0,
            context_max: 0,
        },
        resources: ToolResources {
            apps: Arc::new(crate::agent::tools::ToolRegistry::new()),
            exec: Arc::new(ExecManager::new(task_reg.clone())),
            background: Arc::new(crate::agent::exec::BackgroundTaskManager::new(
                task_reg.clone(),
            )),
            tasks: task_reg,
            file_tracker: Arc::new(FileReadTracker::new()),
            store,
            // 默认按「未回答」返回；需要断言回答的测试自行替换（见 ask_ops 测试）
            ask: Arc::new(NoAnswer),
            // 默认不落快照（测试不触碰真实数据目录）
            snapshot: Arc::new(|_| {}),
        },
        progress,
    }
}

/// 测试用 AskSink：恒返回「未回答」
struct NoAnswer;

#[async_trait::async_trait]
impl super::AskSink for NoAnswer {
    async fn ask(
        &self,
        _questions: Vec<wem_protocol::event::UserQuestion>,
        _auto_resolution_ms: Option<u64>,
    ) -> Option<Vec<wem_protocol::event::QuestionAnswer>> {
        None
    }
}
