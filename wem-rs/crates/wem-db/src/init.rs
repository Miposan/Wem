//! 打开与建表。会话库与知识索引库各建各的表，互不知道对方有哪些表。

use std::path::Path;

use rusqlite::Connection;

use crate::DbInitError;
use crate::sqlite::{SqliteDb, create_session_schema, ensure_knowledge_schema};

/// 打开文件数据库并建好会话与 agent 的表。
pub fn init_db(path: &str) -> Result<crate::Db, DbInitError> {
    let conn = super::open(path)?;
    create_session_schema(&conn)?;
    Ok(SqliteDb::new(conn))
}

/// 内存数据库并建好会话与 agent 的表。测试与临时会话用，不设 PRAGMA。
pub fn init_memory_db() -> crate::Db {
    // 内存库不落盘，打开只会因为 sqlite 自身分配内存失败而出错，没有可恢复的处理办法
    let conn = Connection::open_in_memory().expect("内存数据库创建失败");
    // 内存库上执行的是固定的 CREATE IF NOT EXISTS 语句，没有磁盘和权限因素，
    // 失败只可能是建表语句本身写错了
    create_session_schema(&conn).expect("初始化内存数据库失败");
    SqliteDb::new(conn)
}

/// 打开一个工作空间的知识索引库：表不在这里就建，表结构的版本对不上就清空重建。
/// 每个工作空间一份，放在它自己的 .wem 里
pub fn open_knowledge_index(path: &Path) -> Result<crate::Db, DbInitError> {
    let path = path.to_str().ok_or_else(|| {
        DbInitError::CreateDir(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "路径不是合法的 UTF-8",
        ))
    })?;
    let conn = super::open(path)?;
    ensure_knowledge_schema(&conn)?;
    Ok(SqliteDb::new(conn))
}

/// 内存里的知识索引库。只有测试用
pub fn open_memory_knowledge_index() -> crate::Db {
    // 内存库和写死的建表语句，建不出来只可能是 sqlite 自己出了问题，没有退路
    let conn = Connection::open_in_memory().expect("内存数据库创建失败");
    ensure_knowledge_schema(&conn).expect("在内存库里建索引表");
    SqliteDb::new(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 会话库只建会话与 agent 的表；知识库的表归知识索引库建。两边各建各的
    #[test]
    fn session_database_creates_session_and_agent_tables_only() {
        let db = init_memory_db();
        db.with_connection(|conn| {
            for table in [
                "sessions",
                "agent_messages",
                "agent_history_ops",
                "agent_inputs",
                "background_tasks",
                "agents",
            ] {
                assert!(table_exists(conn, table), "缺少表: {table}");
            }
            assert!(
                !table_exists(conn, "knowledge_blocks") && !table_exists(conn, "index_docs"),
                "会话库不应该建知识库的表"
            );
        });
    }

    /// 查 sqlite_master 只会因为 SQL 写错而失败
    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
        .unwrap()
    }
}
