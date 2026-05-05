//! Wem Workspace — Agent 系统的 block_system 挂载点
//!
//! 在 block_system 根目录下维护 `/wem` 文档树：
//! ```
//! / (ROOT_ID)
//! └── wem/
//!     ├── soul.md
//!     ├── memory/
//!     ├── tasks/
//!     └── skills/
//! ```

use crate::block_system::model::{Block, ROOT_ID};
use crate::block_system::service::block;
use crate::block_system::service::document;
use crate::dto::request::{PropertiesMode, UpdateBlockReq};
use crate::error::AppError;
use crate::repo::Db;

/// /wem 下预留的子目录名
pub const WEM_DIR: &str = "wem";
pub const TASKS_DIR: &str = "tasks";
pub const MEMORY_DIR: &str = "memory";
pub const SKILLS_DIR: &str = "skills";

/// Wem 工作区 ID（缓存，避免重复查询）
static WEM_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// 初始化 /wem 工作区（幂等）
///
/// 首次调用时创建文档树，后续调用直接返回已有的 ID。
/// 返回 /wem 文档的 block ID。
pub fn ensure_workspace(db: &Db) -> Result<String, AppError> {
    if let Some(id) = WEM_ID.get() {
        return Ok(id.clone());
    }

    let wem_id = find_or_create_doc(db, ROOT_ID, WEM_DIR)?;

    // 确保 tasks/memory/skills 子目录存在
    for dir in [TASKS_DIR, MEMORY_DIR, SKILLS_DIR] {
        find_or_create_doc(db, &wem_id, dir)?;
    }

    let _ = WEM_ID.set(wem_id.clone());
    Ok(wem_id)
}

/// 获取 /wem/tasks 目录的 block ID
pub fn tasks_dir_id(db: &Db) -> Result<String, AppError> {
    let wem_id = ensure_workspace(db)?;
    find_doc_by_name(db, &wem_id, TASKS_DIR)
        .map(|b| b.id)
        .ok_or_else(|| AppError::NotFound("/wem/tasks 不存在".to_string()))
}

/// 获取 /wem/memory 目录的 block ID
pub fn memory_dir_id(db: &Db) -> Result<String, AppError> {
    let wem_id = ensure_workspace(db)?;
    find_doc_by_name(db, &wem_id, MEMORY_DIR)
        .map(|b| b.id)
        .ok_or_else(|| AppError::NotFound("/wem/memory 不存在".to_string()))
}

/// 在指定父目录下创建 task 文档
pub fn create_task(db: &Db, title: &str) -> Result<Block, AppError> {
    let parent_id = tasks_dir_id(db)?;
    document::create_document(db, title.to_string(), Some(parent_id), None, None)
}

/// 列出所有 task 文档
pub fn list_tasks(db: &Db) -> Result<Vec<Block>, AppError> {
    let parent_id = tasks_dir_id(db)?;
    let result = document::get_document_children(db, &parent_id)?;
    Ok(result.children)
}

// ─── Task 状态管理 ──────────────────────────────────────────

pub const STATUS_ACTIVE: &str = "active";
pub const STATUS_IDLE: &str = "idle";
pub const STATUS_COMPLETED: &str = "completed";

/// 读取 task 的 status（从 properties["status"]）
pub fn get_task_status(db: &Db, task_id: &str) -> Result<String, AppError> {
    let t = block::get_block(db, task_id, false)?;
    Ok(t.properties.get("status").cloned().unwrap_or(STATUS_IDLE.to_string()))
}

/// 设置 task 状态
pub fn set_task_status(db: &Db, task_id: &str, status: &str) -> Result<(), AppError> {
    let mut props = {
        let t = block::get_block(db, task_id, false)?;
        t.properties.clone()
    };
    props.insert("status".to_string(), status.to_string());
    block::update_block(db, task_id, UpdateBlockReq {
        id: task_id.to_string(),
        block_type: None,
        content: None,
        properties: Some(props),
        properties_mode: PropertiesMode::Replace,
        editor_id: None,
    })?;
    Ok(())
}

/// 查找当前 active 的 task（最多一个）
pub fn find_active_task(db: &Db) -> Result<Option<Block>, AppError> {
    let tasks = list_tasks(db)?;
    Ok(tasks.into_iter().find(|t| {
        t.properties.get("status").map(|s| s.as_str()) == Some(STATUS_ACTIVE)
    }))
}

/// 激活指定 task，同时将之前的 active task 置为 idle
pub fn activate_task(db: &Db, task_id: &str) -> Result<(), AppError> {
    // 先将当前 active 置为 idle
    if let Some(current) = find_active_task(db)? {
        if current.id != task_id {
            set_task_status(db, &current.id, STATUS_IDLE)?;
        }
    }
    set_task_status(db, task_id, STATUS_ACTIVE)
}

/// 创建 task 并设为 active（自动将之前的 active 置为 idle）
pub fn create_active_task(db: &Db, title: &str) -> Result<Block, AppError> {
    let task = create_task(db, title)?;
    // 将之前的 active 置为 idle
    if let Some(current) = find_active_task(db)? {
        if current.id != task.id {
            let _ = set_task_status(db, &current.id, STATUS_IDLE);
        }
    }
    // 新 task 设为 active
    set_task_status(db, &task.id, STATUS_ACTIVE)?;
    // 重新读取带 status 的 block
    block::get_block(db, &task.id, false)
}

/// 读取 task 的 markdown 内容
pub fn read_task_markdown(db: &Db, task_id: &str) -> Result<String, AppError> {
    document::read_doc_markdown(db, task_id)
}

/// 创建 memory 文档
pub fn create_memory(db: &Db, title: &str, content_md: &str) -> Result<Block, AppError> {
    let parent_id = memory_dir_id(db)?;
    let result = document::import_text(db, crate::dto::request::ImportTextReq {
        editor_id: None,
        format: "markdown".to_string(),
        content: content_md.to_string(),
        parent_id: Some(parent_id),
        after_id: None,
        title: Some(title.to_string()),
    })?;
    Ok(result.root)
}

/// 读取 memory 路径下的文档内容
pub fn read_memory(db: &Db, path: &str) -> Result<String, AppError> {
    let full_path = format!("/{}/{}/{}", WEM_DIR, MEMORY_DIR, path);
    document::read_doc_markdown(db, &full_path)
}

/// 重置缓存（测试用）
pub fn reset_cache() {
    // no-op: OnceLock is static and cannot be taken at runtime
}

// ─── 内部辅助 ──────────────────────────────────────────────────

fn find_or_create_doc(db: &Db, parent_id: &str, name: &str) -> Result<String, AppError> {
    if let Some(existing) = find_doc_by_name(db, parent_id, name) {
        return Ok(existing.id);
    }
    let doc = document::create_document(db, name.to_string(), Some(parent_id.to_string()), None, None)?;
    Ok(doc.id)
}

fn find_doc_by_name(db: &Db, parent_id: &str, name: &str) -> Option<Block> {
    document::find_doc_by_name(db, parent_id, name).ok().flatten()
}
