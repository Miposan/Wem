//! SQLite 主存储 —— 知识库的本地权威数据模型。
//!
//! SqliteStore 直接实现 super::DocumentStore + super::BlockStore trait，
//! 是知识库的 单一真相来源。Loro 同步（见 super::loro_backend）
//! 是可选的多端协同插件，从本 store 的事件流派生 CRDT 状态。
//!
//! ## 模块组织（一概念一文件）
//!
//! - documents — DocumentStore impl（文档树 CRUD + 级联删除）
//! - blocks — BlockStore impl（块 CRUD + 定位创建 + 整文档替换）
//! - position — 分数排序算法（fractional index，中点法）
//! - tree_index — 派生索引重建（标题区间/列表嵌套 → parent/level/hpath）
//! - search — 全文搜索（FTS5 + LIKE 兜底）
//!
//! ## 设计原则
//!
//! - 本地操作直写 SQLite：不经过 Loro
//! - 查询走 SQL 索引：O(log n) 而非 O(n) 遍历
//! - 全文搜索走 FTS5：knowledge_blocks_fts 虚拟表
//! - 多端协同时：LoroSync 订阅本 store 的变更 → 生成 CRDT update → 发给远端
//!   → 收到远端 update → 解析 → 写回本 store

#[cfg(test)]
mod sqlite_tests;

mod blocks;
mod documents;
mod position;
mod search;
mod tree_index;

use rusqlite::Connection;

use wem_db::{Db, DbInitError};

use crate::schema;

use super::StoreEvent;

/// SQLite 主存储
pub struct SqliteStore {
    pub(super) db: Db,
    /// 变更事件广播（订阅者：daemon → WS 转发给前端；未来 LoroSync → CRDT update）
    pub(super) events: tokio::sync::broadcast::Sender<StoreEvent>,
}

impl SqliteStore {
    /// 打开存储：先建好知识库的表（都是 IF NOT EXISTS，重复执行没有副作用），
    /// 再补齐派生索引。
    pub fn open(db: Db) -> Result<Self, DbInitError> {
        let (events, _) = tokio::sync::broadcast::channel(256);
        let store = Self { db, events };
        schema::ensure_schema(&store.conn())?;
        // 惰性全量重建派生索引：有块但索引表为空（新库/迁移后）时一次补齐
        store.ensure_tree_indexes();
        Ok(store)
    }

    /// 订阅变更事件（daemon 转发给前端 / 未来 LoroSync 派生 update）
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<StoreEvent> {
        self.events.subscribe()
    }

    /// 发出变更事件（无订阅者时静默忽略）
    pub(super) fn emit(&self, ev: StoreEvent) {
        let _ = self.events.send(ev);
    }

    /// 获取连接锁（自动恢复毒化 Mutex；所有写操作经此串行化）
    pub(super) fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        wem_db::lock_db(&self.db)
    }
}

// ─── 时间戳 ──────────────────────────────────────────────────────

/// 当前时间的 epoch 毫秒（字符串列存储格式，documents/blocks 共用）
pub(super) fn now_epoch_millis() -> String {
    format!(
        "{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    )
}
