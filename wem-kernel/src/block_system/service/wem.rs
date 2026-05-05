//! Wem Workspace — Agent 记忆空间的 block_system 挂载点
//!
//! ```
//! / (ROOT_ID)
//! └── wem/
//!     ├── soul       → 人格指南（含身份）
//!     ├── user       → 用户画像
//!     ├── agents     → 操作指令
//!     ├── longterm/  → 长期记忆
//!     │   └── global → 精选长期记忆
//!     ├── daily/     → 每日笔记
//!     │   └── YYYY-MM-DD
//!     └── skills/    → (预留)
//! ```

use crate::block_system::model::{Block, ROOT_ID};
use crate::block_system::service::{block, document};
use crate::dto::request::{PropertiesMode, UpdateBlockReq};
use crate::error::AppError;
use crate::repo::Db;

pub const WEM_DIR: &str = "wem";
pub const LONGTERM_DIR: &str = "longterm";
pub const DAILY_DIR: &str = "daily";
pub const SKILLS_DIR: &str = "skills";

const WORKSPACE_DOCS: &[(&str, &str)] = &[
    ("soul", include_str!("workspace_templates/soul.md")),
    ("user", include_str!("workspace_templates/user.md")),
    ("agents", include_str!("workspace_templates/agents.md")),
];

static WEM_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// 初始化 /wem 工作区（幂等）
///
/// 注意：内部直接操作 wem_id，不经过 longterm_dir_id / daily_dir_id，
/// 避免递归调用 ensure_workspace 导致栈溢出。
pub fn ensure_workspace(db: &Db) -> Result<String, AppError> {
    if let Some(id) = WEM_ID.get() {
        return Ok(id.clone());
    }

    let wem_id = find_or_create_doc(db, ROOT_ID, WEM_DIR)?;

    // 子目录
    let mut subdir_ids: [Option<String>; 3] = [None, None, None];
    for (i, dir) in [LONGTERM_DIR, DAILY_DIR, SKILLS_DIR].iter().enumerate() {
        subdir_ids[i] = Some(find_or_create_doc(db, &wem_id, dir)?);
    }

    // 标准文档（soul, user, agents）
    for &(name, template) in WORKSPACE_DOCS {
        if find_doc_by_name(db, &wem_id, name).is_none() {
            create_doc_with_content(db, &wem_id, name, template)?;
        }
    }

    // global memory
    let lt_id = subdir_ids[0].as_ref().unwrap();
    if find_doc_by_name(db, lt_id, "global").is_none() {
        create_doc_with_content(db, lt_id, "global", "")?;
    }

    // 今天的 daily note
    let daily_id = subdir_ids[1].as_ref().unwrap();
    let today = today_str();
    if find_doc_by_name(db, daily_id, &today).is_none() {
        create_doc_with_content(db, daily_id, &today, "")?;
    }

    let _ = WEM_ID.set(wem_id.clone());
    Ok(wem_id)
}

// ─── Daily Note ───────────────────────────────────────────────

fn today_str() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// 确保今天的 daily note 存在（幂等）
pub fn ensure_today_note(db: &Db) -> Result<String, AppError> {
    let daily_id = daily_dir_id(db)?;
    let today = today_str();
    if let Some(existing) = find_doc_by_name(db, &daily_id, &today) {
        return Ok(existing.id);
    }
    let doc = create_doc_with_content(db, &daily_id, &today, "")?;
    Ok(doc.id)
}

// ─── Workspace 文档读写 ────────────────────────────────────────

pub fn read_doc(db: &Db, path: &str) -> Result<String, AppError> {
    let full_path = format!("/{}/{}", WEM_DIR, path);
    document::read_doc_markdown(db, &full_path)
}

pub fn write_doc(db: &Db, path: &str, content: &str) -> Result<(), AppError> {
    let wem_id = ensure_workspace(db)?;

    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Err(AppError::BadRequest("Empty path".to_string()));
    }

    let mut parent_id = wem_id;
    for seg in &segments[..segments.len() - 1] {
        parent_id = find_or_create_doc(db, &parent_id, seg)?;
    }

    let doc_name = segments.last().unwrap();
    if let Some(existing) = find_doc_by_name(db, &parent_id, doc_name) {
        block::update_block(db, &existing.id, UpdateBlockReq {
            id: existing.id.clone(),
            block_type: None,
            content: Some(content.to_string()),
            properties: None,
            properties_mode: PropertiesMode::Merge,
            editor_id: None,
        })?;
    } else {
        create_doc_with_content(db, &parent_id, doc_name, content)?;
    }

    Ok(())
}

pub fn list_docs(db: &Db, path: &str) -> Result<Vec<Block>, AppError> {
    let wem_id = ensure_workspace(db)?;

    if path.is_empty() || path == "/" {
        return document::get_document_children(db, &wem_id).map(|r| r.children);
    }

    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut current_id = wem_id;
    for seg in segments {
        current_id = find_doc_by_name(db, &current_id, seg)
            .map(|b| b.id)
            .ok_or_else(|| AppError::NotFound(format!("/wem/{} not found", path)))?;
    }

    document::get_document_children(db, &current_id).map(|r| r.children)
}

pub fn longterm_dir_id(db: &Db) -> Result<String, AppError> {
    let wem_id = ensure_workspace(db)?;
    find_doc_by_name(db, &wem_id, LONGTERM_DIR)
        .map(|b| b.id)
        .ok_or_else(|| AppError::NotFound("/wem/longterm 不存在".to_string()))
}

pub fn daily_dir_id(db: &Db) -> Result<String, AppError> {
    let wem_id = ensure_workspace(db)?;
    find_doc_by_name(db, &wem_id, DAILY_DIR)
        .map(|b| b.id)
        .ok_or_else(|| AppError::NotFound("/wem/daily 不存在".to_string()))
}

// ─── 内部辅助 ──────────────────────────────────────────────────

fn find_or_create_doc(db: &Db, parent_id: &str, name: &str) -> Result<String, AppError> {
    if let Some(existing) = find_doc_by_name(db, parent_id, name) {
        return Ok(existing.id);
    }
    let doc = document::create_document(db, name.to_string(), Some(parent_id.to_string()), None, None)?;
    Ok(doc.id)
}

fn create_doc_with_content(db: &Db, parent_id: &str, name: &str, content: &str) -> Result<Block, AppError> {
    let result = document::import_text(db, crate::dto::request::ImportTextReq {
        editor_id: None,
        format: "markdown".to_string(),
        content: content.to_string(),
        parent_id: Some(parent_id.to_string()),
        after_id: None,
        title: Some(name.to_string()),
    })?;
    Ok(result.root)
}

fn find_doc_by_name(db: &Db, parent_id: &str, name: &str) -> Option<Block> {
    document::find_doc_by_name(db, parent_id, name).ok().flatten()
}
