//! Workspace Loader — 从 block_system 加载 workspace 内容注入 System Prompt
//!
//! 每轮对话都从 DB 加载 workspace 文件内容（OpenClaw 风格）。
//!
//! 加载策略：
//! - L0（始终加载）：soul, user, agents, global memory, today daily note
//! - L1（按需搜索）：其他 daily notes（通过 memory_search）

use crate::block_system::service::wem;
use crate::repo::Db;

pub struct Workspace {
    pub soul: Option<String>,
    pub user: Option<String>,
    pub agents: Option<String>,
    pub global_memory: Option<String>,
    pub today_note: Option<String>,
}

impl Workspace {
    pub fn load(db: &Db) -> Option<Self> {
        let _ = wem::ensure_workspace(db);
        Some(Self {
            soul: read_if_non_empty(db, "soul"),
            user: read_if_non_empty(db, "user"),
            agents: read_if_non_empty(db, "agents"),
            global_memory: read_if_non_empty(db, "longterm/global"),
            today_note: read_today_note(db),
        })
    }
}

fn read_if_non_empty(db: &Db, path: &str) -> Option<String> {
    let content = wem::read_doc(db, path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() { None } else { Some(content) }
}

fn read_today_note(db: &Db) -> Option<String> {
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let path = format!("daily/{}", today);
    let content = wem::read_doc(db, &path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() { None } else { Some(content) }
}
