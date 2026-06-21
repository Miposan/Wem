//! Wem Workspace — Agent 记忆空间的 block_system 初始化
//!
//! 负责一次性创建 /wem 文档树和标准文档。
//! 日常读写由 doc_ops / memory_ops 直接调 document 模块完成。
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

use crate::block_system::model::ROOT_ID;
use crate::block_system::service::document;
use crate::error::AppError;
use crate::repo::Db;

const LONGTERM_DIR: &str = "longterm";
const DAILY_DIR: &str = "daily";
const SKILLS_DIR: &str = "skills";

const WORKSPACE_DOCS: &[(&str, &str)] = &[
    ("soul", include_str!("workspace_templates/soul.md")),
    ("user", include_str!("workspace_templates/user.md")),
    ("agents", include_str!("workspace_templates/agents.md")),
];

static WEM_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// 初始化 /wem 工作区（幂等）。
pub fn ensure_workspace(db: &Db) -> Result<String, AppError> {
    if let Some(id) = WEM_ID.get() {
        return Ok(id.clone());
    }

    let wem_id = find_or_create_doc(db, ROOT_ID, "wem")?;

    // 子目录
    let lt_id = find_or_create_doc(db, &wem_id, LONGTERM_DIR)?;
    let daily_id = find_or_create_doc(db, &wem_id, DAILY_DIR)?;
    let _ = find_or_create_doc(db, &wem_id, SKILLS_DIR)?;

    // 标准文档（soul, user, agents）
    for &(name, template) in WORKSPACE_DOCS {
        if find_doc_by_name(db, &wem_id, name).is_none() {
            create_doc_with_content(db, &wem_id, name, template)?;
        }
    }

    // global memory
    if find_doc_by_name(db, &lt_id, "global").is_none() {
        create_doc_with_content(db, &lt_id, "global", "")?;
    }

    // 今天的 daily note
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    if find_doc_by_name(db, &daily_id, &today).is_none() {
        create_doc_with_content(db, &daily_id, &today, "")?;
    }

    let _ = WEM_ID.set(wem_id.clone());
    Ok(wem_id)
}

// ─── 内部辅助 ──────────────────────────────────────────────────

fn find_or_create_doc(db: &Db, parent_id: &str, name: &str) -> Result<String, AppError> {
    if let Some(existing) = find_doc_by_name(db, parent_id, name) {
        return Ok(existing.id);
    }
    let doc = document::create_document(db, name.to_string(), Some(parent_id.to_string()), None, None)?;
    Ok(doc.id)
}

fn create_doc_with_content(db: &Db, parent_id: &str, name: &str, content: &str) -> Result<String, AppError> {
    let result = document::import_text(db, crate::dto::request::ImportTextReq {
        editor_id: None,
        format: "markdown".to_string(),
        content: content.to_string(),
        parent_id: Some(parent_id.to_string()),
        after_id: None,
        title: Some(name.to_string()),
    })?;
    Ok(result.root.id)
}

fn find_doc_by_name(db: &Db, parent_id: &str, name: &str) -> Option<crate::block_system::model::Block> {
    document::find_doc_by_name(db, parent_id, name).ok().flatten()
}
