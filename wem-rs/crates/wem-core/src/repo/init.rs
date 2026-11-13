//! 数据库初始化。
//!
//! 这里只创建当前版本的表和索引，不读取、不转换旧格式数据。

use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use crate::error::AppError;

use super::schema;

/// 数据库连接的线程安全包装。
pub type Db = Arc<Mutex<Connection>>;

/// 获取数据库锁，自动恢复被毒化的 Mutex。
pub fn lock_db(db: &Db) -> std::sync::MutexGuard<'_, Connection> {
    match db.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("数据库 Mutex 被毒化，恢复中...");
            poisoned.into_inner()
        }
    }
}

/// 初始化文件数据库。
pub fn init_db(path: &str) -> Result<Db, AppError> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(format!("创建数据库目录失败: {e}")))?;
    }

    let conn =
        Connection::open(path).map_err(|e| AppError::Internal(format!("打开数据库失败: {e}")))?;
    init_connection(&conn, true)?;

    if std::env::var("WEM_QUIET").is_err() {
        println!("📦 数据库初始化完成: {path}");
    }
    Ok(Arc::new(Mutex::new(conn)))
}

/// 创建内存数据库。
pub fn init_memory_db() -> Db {
    let conn = Connection::open_in_memory().expect("内存数据库创建失败");
    init_connection(&conn, false).expect("初始化内存数据库失败");
    Arc::new(Mutex::new(conn))
}

/// 在一个连接上创建当前 schema。
fn init_connection(conn: &Connection, enable_pragmas: bool) -> Result<(), AppError> {
    if enable_pragmas {
        conn.execute_batch(schema::PRAGMAS)
            .map_err(|e| AppError::Internal(format!("设置 PRAGMA 失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_SESSIONS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 sessions 表失败: {e}")))?;
    for sql in schema::CREATE_SESSIONS_INDEXES {
        conn.execute_batch(sql)
            .map_err(|e| AppError::Internal(format!("建 sessions 索引失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_AGENT_MESSAGE_LOG_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agent_messages 表失败: {e}")))?;
    for sql in schema::CREATE_AGENT_MESSAGE_LOG_INDEXES {
        conn.execute_batch(sql)
            .map_err(|e| AppError::Internal(format!("建 agent_messages 索引失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_AGENT_HISTORY_OPS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agent_history_ops 表失败: {e}")))?;
    for sql in schema::CREATE_AGENT_HISTORY_OPS_INDEXES {
        conn.execute_batch(sql)
            .map_err(|e| AppError::Internal(format!("建 agent_history_ops 索引失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_AGENT_INPUTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agent_inputs 表失败: {e}")))?;
    for sql in schema::CREATE_AGENT_INPUTS_INDEXES {
        conn.execute_batch(sql)
            .map_err(|e| AppError::Internal(format!("建 agent_inputs 索引失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_BACKGROUND_TASKS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 background_tasks 表失败: {e}")))?;
    for sql in schema::CREATE_BACKGROUND_TASKS_INDEXES {
        conn.execute_batch(sql)
            .map_err(|e| AppError::Internal(format!("建 background_tasks 索引失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_AGENTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agents 表失败: {e}")))?;
    for sql in schema::CREATE_AGENTS_INDEXES {
        conn.execute_batch(sql)
            .map_err(|e| AppError::Internal(format!("建 agents 索引失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_KNOWLEDGE_DOCUMENTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 knowledge_documents 表失败: {e}")))?;
    for sql in schema::CREATE_KNOWLEDGE_DOCUMENTS_INDEXES {
        conn.execute_batch(sql)
            .map_err(|e| AppError::Internal(format!("建 knowledge_documents 索引失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_KNOWLEDGE_BLOCKS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 knowledge_blocks 表失败: {e}")))?;
    for sql in schema::CREATE_KNOWLEDGE_BLOCKS_INDEXES {
        conn.execute_batch(sql)
            .map_err(|e| AppError::Internal(format!("建 knowledge_blocks 索引失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_BLOCK_TREE_INDEX_TABLE)
        .map_err(|e| AppError::Internal(format!("建 block_tree_index 表失败: {e}")))?;
    for sql in schema::CREATE_BLOCK_TREE_INDEX_INDEXES {
        conn.execute_batch(sql)
            .map_err(|e| AppError::Internal(format!("建 block_tree_index 索引失败: {e}")))?;
    }

    conn.execute_batch(schema::CREATE_KNOWLEDGE_FTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 knowledge FTS 表失败: {e}")))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initializes_the_current_schema() {
        let conn = Connection::open_in_memory().unwrap();
        init_connection(&conn, false).unwrap();

        let required = [
            "sessions",
            "agent_messages",
            "agent_history_ops",
            "agent_inputs",
            "background_tasks",
            "agents",
            "knowledge_documents",
            "knowledge_blocks",
        ];
        for table in required {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1
                     )",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "缺少当前 schema 表: {table}");
        }
    }
}
