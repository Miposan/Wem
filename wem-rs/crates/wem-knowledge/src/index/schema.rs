//! 索引库的表。
//!
//! 索引库里没有事实：每一行都能从空间里的文档包重新算出来。表结构变了就把版本号
//! 加一，打开时发现版本对不上就清空重建，不做逐行的迁移。重建的代价是重新扫一遍
//! 空间，换来的是永远不用写迁移代码。
//!
//! 这些表和会话的表、旧的知识库表共用一个数据库文件，各建各的，互相不知道对方。
//! 表名都带 index_ 前缀，不会撞名。

use rusqlite::{Connection, OptionalExtension};

use wem_db::{DbInitError, apply};

/// 索引表结构的版本。改了下面的建表语句就加一。
const VERSION: u32 = 1;

/// 版本号存在 index_meta 表里用的键。
const VERSION_KEY: &str = "schema_version";

// ─── 建表语句 ────────────────────────────────────────────────────

/// 空间里的每一篇文档一行：它在哪个文件里，正文变没变。
const CREATE_DOCS: &str = r#"
CREATE TABLE IF NOT EXISTS index_docs (
    doc_id      TEXT PRIMARY KEY,
    path        TEXT NOT NULL,
    title       TEXT NOT NULL DEFAULT '',
    entry_hash  TEXT NOT NULL,
    mtime_ms    INTEGER NOT NULL,
    size        INTEGER NOT NULL,
    block_count INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_index_docs_path ON index_docs(path);
"#;

/// 每个块一行：它在哪篇、父是谁、排在第几。正文不在这里，取内容回到包里。
const CREATE_BLOCKS: &str = r#"
CREATE TABLE IF NOT EXISTS index_blocks (
    block_id   TEXT PRIMARY KEY,
    doc_id     TEXT NOT NULL,
    parent_id  TEXT,
    df         INTEGER NOT NULL,
    depth      INTEGER NOT NULL,
    block_type TEXT NOT NULL,
    props      TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_index_blocks_doc_df ON index_blocks(doc_id, df);
CREATE INDEX IF NOT EXISTS idx_index_blocks_parent ON index_blocks(parent_id);
"#;

/// 谁引用了谁。doc_id 是发起引用的那个块所在的文档，删一篇时连引用一起删。
const CREATE_REFS: &str = r#"
CREATE TABLE IF NOT EXISTS index_refs (
    target_id  TEXT NOT NULL,
    kind       TEXT NOT NULL,
    from_block TEXT NOT NULL,
    doc_id     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_index_refs_target ON index_refs(target_id, kind);
CREATE INDEX IF NOT EXISTS idx_index_refs_doc ON index_refs(doc_id);
"#;

/// 全文检索。unicode61 不会切开连续的汉字，所以中文靠子串匹配兜底，见存储层的搜索。
const CREATE_FTS: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS index_fts USING fts5(
    block_id, doc_id, body,
    tokenize='unicode61'
);
"#;

const CREATE_META: &str =
    "CREATE TABLE IF NOT EXISTS index_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);";

// ─── 打开与清空 ──────────────────────────────────────────────────

/// 建表，并对版本号：对不上就清空重建。
pub(crate) fn ensure(conn: &Connection) -> Result<(), DbInitError> {
    create_tables(conn)?;
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM index_meta WHERE key = ?1",
            [VERSION_KEY],
            |row| row.get(0),
        )
        .optional()
        .map_err(|source| DbInitError::Schema {
            what: "读索引表结构的版本",
            source,
        })?;
    if stored.as_deref() == Some(VERSION.to_string().as_str()) {
        return Ok(());
    }
    // 没有版本号，或者版本号是旧的：表结构变了，旧行按新结构读不出来
    clear(conn).map_err(|source| DbInitError::Schema {
        what: "清空旧表结构的索引",
        source,
    })?;
    conn.execute(
        "INSERT INTO index_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [VERSION_KEY.to_string(), VERSION.to_string()],
    )
    .map_err(|source| DbInitError::Schema {
        what: "写索引表结构的版本",
        source,
    })?;
    Ok(())
}

/// 删掉全部索引行。表留着，版本号也留着。
pub(crate) fn clear(conn: &Connection) -> rusqlite::Result<()> {
    for sql in [
        "DELETE FROM index_docs;",
        "DELETE FROM index_blocks;",
        "DELETE FROM index_refs;",
        "DELETE FROM index_fts;",
    ] {
        conn.execute_batch(sql)?;
    }
    Ok(())
}

fn create_tables(conn: &Connection) -> Result<(), DbInitError> {
    for (what, sql) in [
        ("建 index_docs 表", CREATE_DOCS),
        ("建 index_blocks 表", CREATE_BLOCKS),
        ("建 index_refs 表", CREATE_REFS),
        ("建 index_fts 表", CREATE_FTS),
        ("建 index_meta 表", CREATE_META),
    ] {
        apply(conn, what, sql)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_exist_and_the_version_is_recorded() {
        let db = wem_db::open_memory_db();
        let conn = wem_db::lock_db(&db);
        ensure(&conn).unwrap();
        for table in [
            "index_docs",
            "index_blocks",
            "index_refs",
            "index_fts",
            "index_meta",
        ] {
            // 查 sqlite_master 只会因为 SQL 写错而失败
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "缺少表: {table}");
        }
        let version: String = conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, VERSION.to_string());
    }

    #[test]
    fn an_older_version_is_wiped_and_rebuilt() {
        let db = wem_db::open_memory_db();
        {
            let conn = wem_db::lock_db(&db);
            ensure(&conn).unwrap();
            conn.execute(
                "INSERT INTO index_docs VALUES ('d1', 'a.wemd', '', 'h', 0, 0, 0)",
                [],
            )
            .unwrap();
            // 假装这些行是按更早的表结构写进去的
            conn.execute("UPDATE index_meta SET value = '0'", [])
                .unwrap();
        }
        {
            let conn = wem_db::lock_db(&db);
            ensure(&conn).unwrap();
            let left: i64 = conn
                .query_row("SELECT COUNT(*) FROM index_docs", [], |row| row.get(0))
                .unwrap();
            assert_eq!(left, 0, "旧结构的行应被清空");
            let version: String = conn
                .query_row(
                    "SELECT value FROM index_meta WHERE key = 'schema_version'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(version, VERSION.to_string());
        }
    }
}
