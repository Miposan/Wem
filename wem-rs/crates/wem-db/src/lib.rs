//! 数据库连接。
//!
//! 会话库（wem-agent 的 repo）和知识库（wem-knowledge）共用这一个入口：连接怎么开、
//! PRAGMA 怎么设、锁怎么拿，只在这里定义。表不在这里建：两边各自建各自的表，
//! 互相不知道对方有哪些表。

#![warn(unreachable_pub)]

use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::Connection;

// ─── PRAGMA 配置 ────────────────────────────────────────────────

/// SQLite 连接时执行的 PRAGMA 语句
///
/// - journal_mode = WAL：写前日志，支持并发读写
/// - foreign_keys = ON：启用外键检查。目前没有任何表声明 FOREIGN KEY 约束，
///   它暂不约束任何行；级联删除靠应用层
/// - busy_timeout = 5000：锁等待 5 秒
/// - cache_size = -64000：64MB 缓存
/// - synchronous = NORMAL：WAL 模式下足够安全
pub const PRAGMAS: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA cache_size = -64000;
PRAGMA synchronous = NORMAL;
"#;

// ─── 连接 ────────────────────────────────────────────────────────

/// 数据库连接的线程安全包装。
pub type Db = Arc<Mutex<Connection>>;

/// 打开或建库失败，带上是哪一步。
#[derive(Debug, thiserror::Error)]
pub enum DbInitError {
    #[error("创建数据库目录失败: {0}")]
    CreateDir(#[source] std::io::Error),

    #[error("打开数据库失败: {0}")]
    Open(#[source] rusqlite::Error),

    #[error("设置 PRAGMA 失败: {0}")]
    Pragma(#[source] rusqlite::Error),

    /// 建表或建索引失败。what 说明建的是哪一张，例如「建 sessions 表」。
    #[error("{what}失败: {source}")]
    Schema {
        what: &'static str,
        #[source]
        source: rusqlite::Error,
    },
}

/// 打开文件数据库：建目录、打开连接、设 PRAGMA。不建任何表。
pub fn open(path: &str) -> Result<Connection, DbInitError> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent).map_err(DbInitError::CreateDir)?;
    }
    let conn = Connection::open(path).map_err(DbInitError::Open)?;
    conn.execute_batch(PRAGMAS).map_err(DbInitError::Pragma)?;
    Ok(conn)
}

/// 打开内存数据库并包成 Db，不设 PRAGMA。测试和临时库用，表由调用方自己建。
pub fn open_memory_db() -> Db {
    // 内存库不落盘，打开只会因为 sqlite 自身分配内存失败而出错，没有可恢复的处理办法
    let conn = Connection::open_in_memory().expect("内存数据库创建失败");
    Arc::new(Mutex::new(conn))
}

// ─── 建表与加锁 ──────────────────────────────────────────────────

/// 执行一条建表或建索引语句。what 是失败信息里说明是哪一步的那句话。
pub fn apply(conn: &Connection, what: &'static str, sql: &str) -> Result<(), DbInitError> {
    conn.execute_batch(sql)
        .map_err(|source| DbInitError::Schema { what, source })
}

/// 获取数据库锁，自动恢复被毒化的 Mutex。
pub fn lock_db(db: &Db) -> MutexGuard<'_, Connection> {
    match db.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("数据库 Mutex 被毒化，恢复中...");
            poisoned.into_inner()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_database_is_in_wal_mode() {
        let path = std::env::temp_dir().join(format!("wem-db-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let conn = open(path.to_str().expect("临时目录路径是合法 UTF-8"))
            .expect("临时目录可写，打开一个新库不会失败");
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("PRAGMA journal_mode 总会返回一行");
        assert_eq!(mode, "wal");
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn apply_names_the_failed_statement() {
        let db = open_memory_db();
        let err = apply(&lock_db(&db), "建 t 表", "CREATE TABLE t (")
            .expect_err("残缺的建表语句必然被 SQLite 拒绝");
        assert!(
            err.to_string().starts_with("建 t 表失败: "),
            "错误信息应带上是哪一步: {err}"
        );
    }
}
