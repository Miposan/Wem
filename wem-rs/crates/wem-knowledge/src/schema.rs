//! 知识库的表结构。
//!
//! 建表 DDL 与索引只在这里。连接和 PRAGMA 在 wem-db，由 SqliteStore::open 拿到连接后
//! 调 ensure_schema 建表。会话与 agent 的表在 wem-agent 的 repo 里，两边互不知道
//! 对方有哪些表。
//!
//! ## 表结构
//!
//! | 表 | 用途 |
//! |----|------|
//! | knowledge_documents | 知识库文档树（Document 领域实体） |
//! | knowledge_blocks | 文档内容块（Block，逻辑平铺存储） |
//! | block_tree_index | 块树派生索引（可重建，非权威） |
//! | knowledge_blocks_fts | 全文搜索虚拟表 |
//!
//! ## 外键与级联：PRAGMA 已开，约束尚未建立
//!
//! 连接建立时执行 PRAGMA foreign_keys = ON（见 wem-db），但下面所有 CREATE TABLE 都
//! 没有 FOREIGN KEY 约束——这条 PRAGMA 当前不约束任何一行。补约束要重建表并迁移
//! 已有库（SQLite 的 ALTER TABLE 不能追加外键），不是「顺手加一句 DDL」。所以现状
//! 是：级联删除与引用完整性全部靠应用层，数据库不兜底——写漏一处就会留下孤儿行，
//! 读的时候按 id 查不到父，静默。
//!
//! | 关系 | 应用层在哪保证 |
//! |------|----------------|
//! | knowledge_documents → knowledge_blocks / block_tree_index / knowledge_blocks_fts | storage/sqlite/documents.rs 的 delete_document 逐表 DELETE |
//!
//! 补约束的迁移（未做，见 docs/10-knowledge/02-storage.md 第七节）：建带外键的
//! 新表 → 拷数据（顺带清孤儿行）→ 删旧表 → 改名 → 重建索引，全程一个事务，
//! 由 PRAGMA user_version 判版本触发——这套版本控制机制现在还没有。

use rusqlite::Connection;

use wem_db::{DbInitError, apply};

// ─── knowledge_documents 表 ──────────────────────────────────────

/// 知识库文档索引表（Document 领域实体）
pub(crate) const CREATE_KNOWLEDGE_DOCUMENTS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS knowledge_documents (
    doc_id          TEXT PRIMARY KEY,
    title           TEXT NOT NULL DEFAULT '',
    icon            TEXT,
    parent_doc_id   TEXT,
    file_ids        TEXT NOT NULL DEFAULT '[]',
    tags            TEXT NOT NULL DEFAULT '[]',
    created         TEXT NOT NULL,
    modified        TEXT NOT NULL,
    author          TEXT NOT NULL DEFAULT 'system',
    permission      TEXT
);
"#;

pub(crate) const CREATE_KNOWLEDGE_DOCUMENTS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_kdocs_parent ON knowledge_documents(parent_doc_id);",
    "CREATE INDEX IF NOT EXISTS idx_kdocs_modified ON knowledge_documents(modified DESC);",
];

// ─── knowledge_blocks 表 ─────────────────────────────────────────

/// 知识库内容块表（Block 领域实体）
///
/// 逻辑平铺存储：块按 sort 线性顺序，无物理父子。树关系由派生索引
/// block_tree_index 表达（标题区间/列表缩进推导，写入时物化，可重建）。
pub(crate) const CREATE_KNOWLEDGE_BLOCKS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS knowledge_blocks (
    block_id        TEXT PRIMARY KEY,
    doc_id          TEXT NOT NULL,
    block_type      TEXT NOT NULL,
    content         TEXT,
    properties      TEXT NOT NULL DEFAULT '{}',
    ref_id          TEXT,
    sort            TEXT NOT NULL DEFAULT 'a0',
    indent          INTEGER NOT NULL DEFAULT 0,
    created         TEXT NOT NULL,
    modified        TEXT NOT NULL,
    author          TEXT NOT NULL DEFAULT 'system'
);
"#;

pub(crate) const CREATE_KNOWLEDGE_BLOCKS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_kblocks_doc ON knowledge_blocks(doc_id);",
    "CREATE INDEX IF NOT EXISTS idx_kblocks_doc_sort ON knowledge_blocks(doc_id, sort);",
    "CREATE INDEX IF NOT EXISTS idx_kblocks_type ON knowledge_blocks(doc_id, block_type);",
    "CREATE INDEX IF NOT EXISTS idx_kblocks_modified ON knowledge_blocks(modified DESC);",
];

// ─── block_tree_index 派生索引表（树关系，可重建）────────────────

/// 块树派生索引：标题区间/列表缩进推导的父块与层级。
///
/// 纯派生：任何时候可从 knowledge_blocks 全量重建，不是权威数据。
/// 查询树关系（折叠/大纲/子块）走此表；编辑只改 knowledge_blocks。
pub(crate) const CREATE_BLOCK_TREE_INDEX_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS block_tree_index (
    block_id  TEXT PRIMARY KEY,
    doc_id    TEXT NOT NULL,
    parent_id TEXT,
    level     INTEGER NOT NULL DEFAULT 0,
    hpath     TEXT NOT NULL DEFAULT ''
);
"#;

pub(crate) const CREATE_BLOCK_TREE_INDEX_INDEXES: &[&str] =
    &["CREATE INDEX IF NOT EXISTS idx_tree_parent ON block_tree_index(parent_id);"];

// ─── knowledge_blocks_fts 全文搜索虚拟表 ─────────────────────────

/// 知识库全文搜索虚拟表
pub(crate) const CREATE_KNOWLEDGE_FTS_TABLE: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_blocks_fts USING fts5(
    block_id, doc_id, content,
    tokenize='unicode61'
);
"#;

// ─── 建表 ────────────────────────────────────────────────────────

/// 在连接上创建知识库的表和索引。语句都带 IF NOT EXISTS，重复执行没有副作用。
pub(crate) fn ensure_schema(conn: &Connection) -> Result<(), DbInitError> {
    apply(
        conn,
        "建 knowledge_documents 表",
        CREATE_KNOWLEDGE_DOCUMENTS_TABLE,
    )?;
    for sql in CREATE_KNOWLEDGE_DOCUMENTS_INDEXES {
        apply(conn, "建 knowledge_documents 索引", sql)?;
    }
    apply(
        conn,
        "建 knowledge_blocks 表",
        CREATE_KNOWLEDGE_BLOCKS_TABLE,
    )?;
    for sql in CREATE_KNOWLEDGE_BLOCKS_INDEXES {
        apply(conn, "建 knowledge_blocks 索引", sql)?;
    }
    apply(
        conn,
        "建 block_tree_index 表",
        CREATE_BLOCK_TREE_INDEX_TABLE,
    )?;
    for sql in CREATE_BLOCK_TREE_INDEX_INDEXES {
        apply(conn, "建 block_tree_index 索引", sql)?;
    }
    apply(conn, "建 knowledge FTS 表", CREATE_KNOWLEDGE_FTS_TABLE)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_the_knowledge_tables() {
        let db = wem_db::open_memory_db();
        ensure_schema(&wem_db::lock_db(&db))
            .expect("内存库上执行固定的建表语句，没有磁盘和权限因素");
        for name in [
            "knowledge_documents",
            "knowledge_blocks",
            "block_tree_index",
            "knowledge_blocks_fts",
        ] {
            // 查询 sqlite_master 只会因为 SQL 写错而失败
            let exists: bool = wem_db::lock_db(&db)
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                    [name],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "缺少表: {name}");
        }
    }
}
