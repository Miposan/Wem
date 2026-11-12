//! 跨 Agent 共享的执行资源。
//!
//! 这些对象支撑工具执行和会话生命周期，但不参与工具声明与安装。
//! 由装配层创建一次，再分别注入 Session 和 AgentLoop。

use std::sync::Arc;

use tokio::sync::broadcast;

use crate::agent::apps::AppHost;
use crate::agent::exec::{BackgroundTaskManager, ExecManager};
use crate::agent::tasks::TaskRegistry;
use crate::agent::tools::file_tracker::FileReadTracker;
use crate::repo::Db;

/// Agent 执行所需的共享服务。
///
/// 任务登记、进程管理、后台任务和文件读取追踪共享同一生命周期；工具目录
/// 只引用这些资源，不拥有它们。
pub struct ExecutionResources {
    pub tasks: Arc<TaskRegistry>,
    pub processes: Arc<ExecManager>,
    pub background: Arc<BackgroundTaskManager>,
    pub file_tracker: Arc<FileReadTracker>,
    pub apps: Arc<AppHost>,
}

impl ExecutionResources {
    #[cfg(test)]
    pub fn new_for_test(db: Option<Db>) -> Self {
        let (change_tx, _) = broadcast::channel(64);
        Self::for_session(db, String::new(), change_tx)
    }

    pub(crate) fn for_session(
        db: Option<Db>,
        session_id: String,
        change_tx: broadcast::Sender<String>,
    ) -> Self {
        let tasks = Arc::new(TaskRegistry::for_session(session_id.clone(), change_tx));
        let mut background = BackgroundTaskManager::new(session_id, tasks.clone());
        if let Some(db) = db {
            background.set_db(db);
        }
        Self {
            processes: Arc::new(ExecManager::new(tasks.clone())),
            background: Arc::new(background),
            tasks,
            file_tracker: Arc::new(FileReadTracker::new()),
            apps: Arc::new(AppHost::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tasks::{TaskKind, TaskRecord, TaskStatus};

    fn task(id: &str) -> TaskRecord {
        TaskRecord {
            id: id.into(),
            agent_id: "main".into(),
            kind: TaskKind::background_command(),
            name: String::new(),
            summary: id.into(),
            progress: None,
            state_ref: None,
            status: TaskStatus::Running,
            output: None,
            stop: None,
            started_at: "10:00".into(),
            updated_at: "10:00".into(),
        }
    }

    #[test]
    fn execution_resources_are_isolated_per_session() {
        let first = ExecutionResources::new_for_test(None);
        let second = ExecutionResources::new_for_test(None);

        first.tasks.register(task("first"));

        assert_eq!(first.tasks.list().len(), 1);
        assert!(second.tasks.list().is_empty());
    }
}
