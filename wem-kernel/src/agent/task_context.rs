//! TaskContext — 从 block_system 加载 Task 上下文
//!
//! 负责将 task 文档的内容组装为 Agent 可用的上下文。
//! Session 无状态化的关键组件：每次请求动态加载所需上下文。

use crate::block_system::service::wem;
use crate::error::AppError;
use crate::repo::Db;

/// Agent 上下文：一个 task 的完整信息
#[derive(Debug, Clone)]
pub struct TaskContext {
    pub id: String,
    pub title: String,
    pub content_md: String,
}

impl TaskContext {
    /// 格式化为可注入 system prompt 的文本
    pub fn to_prompt_section(&self) -> String {
        if self.content_md.is_empty() {
            return format!("## Current Task: {}\n(No context yet)\n", self.title);
        }
        format!("## Current Task: {}\n{}\n", self.title, self.content_md)
    }
}

/// Task 摘要（用于列表展示和 Router 选择）
#[derive(Debug, Clone)]
pub struct TaskSummary {
    pub id: String,
    pub title: String,
}

impl TaskSummary {
    /// 格式化给 Router 参考的紧凑描述
    pub fn to_router_line(&self) -> String {
        format!("- [{}] {}", &self.id[..8.min(self.id.len())], self.title)
    }
}

/// 从 block_system 加载上下文
pub struct ContextLoader;

impl ContextLoader {
    /// 确保 /wem 工作区已初始化
    pub fn ensure_workspace(db: &Db) -> Result<String, AppError> {
        wem::ensure_workspace(db)
    }

    /// 按 ID 加载 task 上下文（Focus 模式）
    pub fn load_task(db: &Db, task_id: &str) -> Result<TaskContext, AppError> {
        let content_md = wem::read_task_markdown(db, task_id)?;
        let doc = crate::block_system::service::block::get_block(db, task_id, false)?;
        let title = String::from_utf8_lossy(&doc.content).to_string();
        Ok(TaskContext {
            id: task_id.to_string(),
            title,
            content_md,
        })
    }

    /// 列出所有 tasks 摘要（供 Router 选择）
    pub fn list_tasks(db: &Db) -> Result<Vec<TaskSummary>, AppError> {
        let tasks = wem::list_tasks(db)?;
        Ok(tasks
            .into_iter()
            .map(|b| TaskSummary {
                id: b.id,
                title: String::from_utf8_lossy(&b.content).to_string(),
            })
            .collect())
    }

    /// 创建新 task 并返回上下文
    pub fn create_task(db: &Db, title: &str) -> Result<TaskContext, AppError> {
        let doc = wem::create_task(db, title)?;
        Ok(TaskContext {
            id: doc.id,
            title: title.to_string(),
            content_md: String::new(),
        })
    }

    /// 加载 memory 文档内容
    pub fn load_memory(db: &Db, path: &str) -> Result<String, AppError> {
        wem::read_memory(db, path)
    }

    /// 加载 soul（人格定义）
    pub fn load_soul(db: &Db) -> Option<String> {
        wem::ensure_workspace(db).ok().and_then(|wem_id| {
            crate::block_system::service::document::find_doc_by_name(db, &wem_id, "soul")
                .ok()
                .flatten()
                .and_then(|doc| wem::read_task_markdown(db, &doc.id).ok())
        })
    }
}
