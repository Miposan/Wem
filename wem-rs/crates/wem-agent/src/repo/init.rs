//! 会话库初始化。
//!
//! 连接怎么开、PRAGMA 怎么设在 wem-db。这里只建会话与 agent 的表和索引，
//! 不读取、不转换旧格式数据。知识库的表由 wem-knowledge 自己建，这里不知道它们。

use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use wem_db::DbInitError;

use super::schema;

pub use wem_db::{Db, lock_db};

/// 初始化文件数据库：建会话与 agent 的表。
pub fn init_db(path: &str) -> Result<Db, DbInitError> {
    let conn = wem_db::open(path)?;
    migrate(&conn)?;
    create_schema(&conn)?;

    if std::env::var("WEM_QUIET").is_err() {
        println!("📦 数据库初始化完成: {path}");
    }
    Ok(Arc::new(Mutex::new(conn)))
}

/// 创建内存数据库并建好会话与 agent 的表。测试与临时会话用。
pub fn init_memory_db() -> Db {
    let db = wem_db::open_memory_db();
    // 内存库上执行的是固定的 CREATE IF NOT EXISTS 语句，没有磁盘和权限因素，
    // 失败只可能是建表语句本身写错了
    create_schema(&lock_db(&db)).expect("初始化内存数据库失败");
    db
}

/// 旧库的列名迁移。检查一次，旧列名在就改，之后每次都是空转。
///
/// 会话的归属列原来叫 workspace（那时它指的是「工作空间」，也就是打开的那个文件夹），
/// 现在叫 folder。SQLite 的 RENAME COLUMN 会同时改写已有的索引定义；旧索引名丢掉，
/// 新索引由 create_schema 建。它必须跑在建索引之前：旧库上 CREATE INDEX 指向的
/// folder 列还不存在。
fn migrate(conn: &Connection) -> Result<(), DbInitError> {
    let legacy: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'workspace')",
            [],
            |row| row.get(0),
        )
        .map_err(|source| DbInitError::Schema {
            what: "检查 sessions 的旧列名",
            source,
        })?;
    if !legacy {
        return Ok(());
    }
    wem_db::apply(
        conn,
        "把 sessions.workspace 改名为 folder",
        "ALTER TABLE sessions RENAME COLUMN workspace TO folder;
         DROP INDEX IF EXISTS idx_sessions_workspace;",
    )
}

/// 在一个连接上创建会话与 agent 的表和索引。
fn create_schema(conn: &Connection) -> Result<(), DbInitError> {
    wem_db::apply(conn, "建 sessions 表", schema::CREATE_SESSIONS_TABLE)?;
    for sql in schema::CREATE_SESSIONS_INDEXES {
        wem_db::apply(conn, "建 sessions 索引", sql)?;
    }

    wem_db::apply(
        conn,
        "建 agent_messages 表",
        schema::CREATE_AGENT_MESSAGE_LOG_TABLE,
    )?;
    for sql in schema::CREATE_AGENT_MESSAGE_LOG_INDEXES {
        wem_db::apply(conn, "建 agent_messages 索引", sql)?;
    }

    wem_db::apply(
        conn,
        "建 agent_history_ops 表",
        schema::CREATE_AGENT_HISTORY_OPS_TABLE,
    )?;
    for sql in schema::CREATE_AGENT_HISTORY_OPS_INDEXES {
        wem_db::apply(conn, "建 agent_history_ops 索引", sql)?;
    }

    wem_db::apply(
        conn,
        "建 agent_inputs 表",
        schema::CREATE_AGENT_INPUTS_TABLE,
    )?;
    for sql in schema::CREATE_AGENT_INPUTS_INDEXES {
        wem_db::apply(conn, "建 agent_inputs 索引", sql)?;
    }

    wem_db::apply(
        conn,
        "建 background_tasks 表",
        schema::CREATE_BACKGROUND_TASKS_TABLE,
    )?;
    for sql in schema::CREATE_BACKGROUND_TASKS_INDEXES {
        wem_db::apply(conn, "建 background_tasks 索引", sql)?;
    }

    wem_db::apply(conn, "建 agents 表", schema::CREATE_AGENTS_TABLE)?;
    for sql in schema::CREATE_AGENTS_INDEXES {
        wem_db::apply(conn, "建 agents 索引", sql)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_session_and_agent_tables_only() {
        let db = init_memory_db();
        let conn = lock_db(&db);
        for table in [
            "sessions",
            "agent_messages",
            "agent_history_ops",
            "agent_inputs",
            "background_tasks",
            "agents",
        ] {
            assert!(table_exists(&conn, table), "缺少表: {table}");
        }
        // 知识库的表归 wem-knowledge 建。这条断言钉住两边各建各的的边界。
        assert!(
            !table_exists(&conn, "knowledge_blocks"),
            "会话库不应该建知识库的表"
        );
    }

    /// 旧库的 sessions 表用 workspace 列名：迁移后数据还在，列名换成 folder
    #[test]
    fn a_legacy_workspace_column_is_renamed() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, workspace TEXT, title TEXT);
             INSERT INTO sessions (id, workspace, title) VALUES ('s1', 'C:/demo', '旧的');",
        )
        .unwrap();
        migrate(&conn).expect("迁移只会在 SQL 写错时失败");
        let folder: String = conn
            .query_row("SELECT folder FROM sessions WHERE id = 's1'", [], |row| {
                row.get(0)
            })
            .expect("迁移后应有 folder 列");
        assert_eq!(folder, "C:/demo", "迁移不应动数据");
    }

    /// 新库上迁移空转：列本来就叫 folder
    #[test]
    fn migration_is_a_no_op_on_a_new_database() {
        let db = init_memory_db();
        migrate(&lock_db(&db)).expect("新库上迁移不应做任何事");
    }

    /// 查 sqlite_master 只会因为 SQL 写错而失败。
    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
        .unwrap()
    }
}
