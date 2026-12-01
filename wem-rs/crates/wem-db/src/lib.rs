//! 存储层：连接怎么开、PRAGMA 怎么设、表怎么建、行怎么读写，都只在这里。
//!
//! 上层（wem-agent 的会话库、wem-knowledge 的索引库）只认识 store 里的契约与
//! rows 里的行类型，不认识 SQLite：连接由 SqliteDb 自己持有，不往外发；错误在
//! 边界上翻成 RepoError。行里只存定位列与 JSON 正文，JSON 到领域对象的折叠留在
//! 上层——存储层不知道 AgentConfig、LedgerMessage 是什么。
//!
//! - rows — 行类型：表里一行长什么样
//! - store — 存储契约：按领域操作切（会话 / agent / 后台任务 / 知识索引），不按表切
//! - sqlite — 契约的 SQLite 实现：SQL、行映射、建表
//! - init — 打开与建表：会话库、内存库、知识索引库

#![warn(unreachable_pub)]

mod init;
mod rows;
mod sqlite;
mod store;

use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::Connection;

pub use init::{init_db, init_memory_db, open_knowledge_index, open_memory_knowledge_index};
pub use rows::*;
pub use sqlite::SqliteDb;
pub use store::{
    AgentStore, InputWrite, KnowledgeIndex, NewAgent, NewMessage, SessionStore, Store, TaskStore,
};

/// 连接类型只在测试与迁移直连时用到（SqliteDb::with_connection）；业务代码经 store
/// 契约，不碰它。从这里转出，上层就不必直接依赖 rusqlite
pub use rusqlite::Connection as RawConnection;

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

/// 一条数据库连接的句柄：会话库与每个工作空间的知识索引库各一条。
/// 上层拿它当 store 契约用（`&db` 直接 coerce 成 `&dyn SessionStore`），不接触连接
pub type Db = Arc<SqliteDb>;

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

/// 存储操作失败。SQLite 的错误只在本 crate 出现，边界上翻成它：上层按 Display
/// 报错、按 Err 分支处理，不认识 rusqlite 的错误枚举
#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    /// 存的是坏的：行在、但正文解析不出来，或账本里的位置对不上调用方的假设
    #[error("{0}")]
    Corrupt(String),
}

// ─── 打开、建表与加锁 ──────────────────────────────────────────────

/// 打开文件数据库：建目录、打开连接、设 PRAGMA。不建任何表。
fn open(path: &str) -> Result<Connection, DbInitError> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent).map_err(DbInitError::CreateDir)?;
    }
    let conn = Connection::open(path).map_err(DbInitError::Open)?;
    conn.execute_batch(PRAGMAS).map_err(DbInitError::Pragma)?;
    Ok(conn)
}

/// 执行一条建表或建索引语句。what 是失败信息里说明是哪一步的那句话。
fn apply(conn: &Connection, what: &'static str, sql: &str) -> Result<(), DbInitError> {
    conn.execute_batch(sql)
        .map_err(|source| DbInitError::Schema { what, source })
}

/// 拿连接锁，自动恢复被毒化的 Mutex：锁里只有数据库操作，毒化不会留下半截的
/// 内存状态，丢掉的只是一次请求
fn lock(conn: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    match conn.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("数据库 Mutex 被毒化，恢复中...");
            poisoned.into_inner()
        }
    }
}

/// 当前时刻的 UTC Unix 毫秒：写入时刻落在列上，与上层给的 ISO 时刻同源不同形
fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_database_is_in_wal_mode() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let path = dir.path().join("wem.sqlite");
        let db = init_db(path.to_str().expect("临时目录路径是合法 UTF-8"))
            .expect("临时目录可写，打开一个新库不会失败");
        let mode: String = db.with_connection(|conn| {
            conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))
                .expect("PRAGMA journal_mode 总会返回一行")
        });
        assert_eq!(mode, "wal");
    }

    #[test]
    fn apply_names_the_failed_statement() {
        let db = init_memory_db();
        let err = db
            .with_connection(|conn| apply(conn, "建 t 表", "CREATE TABLE t ("))
            .expect_err("残缺的建表语句必然被 SQLite 拒绝");
        assert!(
            err.to_string().starts_with("建 t 表失败: "),
            "错误信息应带上是哪一步: {err}"
        );
    }
}
