//! Workspace Loader — 从 Block System 加载 workspace 内容注入 System Prompt
//!
//! 每轮对话都从数据库重新加载 workspace 文件内容（OpenClaw 风格），
//! 确保用户在前端修改的 workspace 文档能即时反映到 Agent 的上下文中。
//!
//! ## 加载策略
//!
//! 当前实现为 L0 全量加载（始终加载以下所有内容）：
//! - `/wem/soul` — Agent 人格
//! - `/wem/user` — 用户画像
//! - `/wem/agents` — 操作指令
//! - `/wem/longterm/global` — 精选长期记忆
//! - `/wem/daily/YYYY-MM-DD` — 今日笔记
//!
//! 后续按 Stable/Dynamic 分层：soul/user/agents 放 Stable Layer，
//! longterm/daily 放 Dynamic Layer。

use crate::block_system::service::{document, wem};
use crate::repo::Db;

/// Workspace 内容的加载结果，每个字段对应一个 workspace 文档。
/// None 表示该文档为空或不存在。
pub struct Workspace {
    pub soul: Option<String>,           // Agent 人格
    pub user: Option<String>,           // 用户画像
    pub agents: Option<String>,         // 操作指令
    pub global_memory: Option<String>,  // 精选长期记忆
    pub today_note: Option<String>,     // 今日笔记（自动按日期选择）
}

impl Workspace {
    pub fn load(db: &Db) -> Option<Self> {
        let _ = wem::ensure_workspace(db);
        Some(Self {
            soul: read_if_non_empty(db, "wem/soul"),
            user: read_if_non_empty(db, "wem/user"),
            agents: read_if_non_empty(db, "wem/agents"),
            global_memory: read_if_non_empty(db, "wem/longterm/global"),
            today_note: read_today_note(db),
        })
    }
}

/// 读取指定路径的文档，如果内容为空或不存在则返回 None
fn read_if_non_empty(db: &Db, path: &str) -> Option<String> {
    let content = document::read_doc_markdown(db, path).ok()?;
    if content.trim().is_empty() { None } else { Some(content) }
}

/// 读取当天的 daily note，路径为 wem/daily/YYYY-MM-DD
fn read_today_note(db: &Db) -> Option<String> {
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let path = format!("wem/daily/{}", today);
    let content = document::read_doc_markdown(db, &path).ok()?;
    if content.trim().is_empty() { None } else { Some(content) }
}
