//! 数据库初始化
//!
//! 负责数据库的创建、建表、迁移和种子数据。
//! 与运行时数据访问（repo/mod.rs）彻底分离。

use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use crate::error::AppError;
const ROOT_ID: &str = "stub-root"; // TODO 老 root 块逻辑，新 knowledge 待删

use super::schema;

/// 数据库连接的线程安全包装
pub type Db = Arc<Mutex<Connection>>;

/// 获取数据库锁，自动恢复被毒化的 Mutex
///
/// 如果某个线程在持有锁期间 panic，Mutex 会被标记为"毒化"，
/// 后续 `.lock().unwrap()` 会 panic。这里恢复毒化锁以保证服务可用。
pub fn lock_db(db: &Db) -> std::sync::MutexGuard<'_, Connection> {
    match db.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("数据库 Mutex 被毒化，恢复中...");
            poisoned.into_inner()
        }
    }
}

/// 初始化文件数据库
pub fn init_db(path: &str) -> Result<Db, AppError> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(format!("创建数据库目录失败: {}", e)))?;
    }

    let conn = Connection::open(path)
        .map_err(|e| AppError::Internal(format!("打开数据库失败: {}", e)))?;

    init_connection(&conn, true)?;

    // 静默模式（KB CLI 等脚本场景）：不打印启动日志
    if std::env::var("WEM_QUIET").is_err() {
        println!("📦 数据库初始化完成: {}", path);
    }
    Ok(Arc::new(Mutex::new(conn)))
}

/// 创建内存数据库
///
/// 复用 `init_connection` 的完整流程，但使用 `:memory:` SQLite。
/// 供 CLI 和测试使用。
pub fn init_memory_db() -> Db {
    let conn = Connection::open_in_memory()
        .expect("内存数据库创建失败");

    init_connection(&conn, false).expect("初始化内存数据库失败");

    Arc::new(Mutex::new(conn))
}

/// 对单个连接执行完整的初始化流程
///
/// PRAGMA → 建表 → 建索引 → 迁移 → 种子数据。
/// `enable_pragmas`: 文件数据库开启 WAL 等优化，内存数据库跳过。
fn init_connection(conn: &Connection, enable_pragmas: bool) -> Result<(), AppError> {
    if enable_pragmas {
        conn.execute_batch(schema::PRAGMAS)
            .map_err(|e| AppError::Internal(format!("设置 PRAGMA 失败: {}", e)))?;
    }

    conn.execute_batch(schema::CREATE_BLOCKS_TABLE)
        .map_err(|e| AppError::Internal(format!("建表失败: {}", e)))?;
    for idx_sql in schema::CREATE_BLOCKS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建索引失败: {}", e)))?;
    }

    if enable_pragmas {
        conn.execute_batch("ALTER TABLE batches RENAME TO operations").ok();
        conn.execute_batch("ALTER TABLE operations RENAME COLUMN operation_id TO editor_id").ok();
        conn.execute_batch("ALTER TABLE changes RENAME COLUMN batch_id TO operation_id").ok();
    }

    conn.execute_batch(schema::CREATE_OPERATIONS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 operations 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_OPERATIONS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 operations 索引失败: {}", e)))?;
    }

    conn.execute_batch(schema::CREATE_CHANGES_TABLE)
        .map_err(|e| AppError::Internal(format!("建 changes 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_CHANGES_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 changes 索引失败: {}", e)))?;
    }

    conn.execute_batch(schema::CREATE_SNAPSHOTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 snapshots 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_SNAPSHOTS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 snapshots 索引失败: {}", e)))?;
    }

    conn.execute_batch(schema::CREATE_AGENT_SESSIONS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agent_sessions 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_AGENT_SESSIONS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 agent_sessions 索引失败: {}", e)))?;
    }

    conn.execute_batch(schema::CREATE_AGENT_MESSAGES_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agent_messages 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_AGENT_MESSAGES_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 agent_messages 索引失败: {}", e)))?;
    }

    // 标签表
    conn.execute_batch(schema::CREATE_TAGS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 tags 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_TAGS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 tags 索引失败: {}", e)))?;
    }

    // ─── knowledge 系统表（新架构：SQLite 主存储 + Loro 可选同步）────

    conn.execute_batch(schema::CREATE_KNOWLEDGE_DOCUMENTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 knowledge_documents 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_KNOWLEDGE_DOCUMENTS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 knowledge_documents 索引失败: {}", e)))?;
    }

    conn.execute_batch(schema::CREATE_KNOWLEDGE_BLOCKS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 knowledge_blocks 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_KNOWLEDGE_BLOCKS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 knowledge_blocks 索引失败: {}", e)))?;
    }

    // 块树派生索引表（标题/缩进推导，可重建；store 首次使用时全量重建）
    conn.execute_batch(schema::CREATE_BLOCK_TREE_INDEX_TABLE)
        .map_err(|e| AppError::Internal(format!("建 block_tree_index 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_BLOCK_TREE_INDEX_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 block_tree_index 索引失败: {}", e)))?;
    }

    // FTS 全文搜索虚拟表
    conn.execute_batch(schema::CREATE_FTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 FTS 表失败: {}", e)))?;
    conn.execute_batch(schema::CREATE_KNOWLEDGE_FTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 knowledge FTS 表失败: {}", e)))?;

    // agent_sessions 表迁移
    conn.execute_batch("ALTER TABLE agent_sessions ADD COLUMN max_context_tokens INTEGER").ok();
    conn.execute_batch("ALTER TABLE agent_sessions ADD COLUMN system_prompt TEXT").ok();
    conn.execute_batch("ALTER TABLE agent_sessions ADD COLUMN todos TEXT DEFAULT '[]'").ok();

    ensure_root_block(conn)?;

    Ok(())
}

/// 迁移：物理块树（parent_block_id + position）→ 逻辑平铺（sort + indent）
///
/// 旧 schema 的 `knowledge_blocks` 有 `parent_block_id` + `position`（per-parent 排序）。
/// 新 schema 平铺：`sort` 是文档级全局线性序，`indent` 是列表缩进。
///
/// 反推规则：
/// - `sort`：每篇文档内按树的先序遍历生成等宽递增序号（字典序 = 数字序，兼容中点法）
/// - `indent`：列表块取其树深度，其余为 0
///
/// 幂等：新库无 `parent_block_id` 列则跳过。迁移后派生索引表留空，
/// 由 store 首次使用时全量重建。
fn ensure_root_block(conn: &Connection) -> Result<(), AppError> {
    let exists: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM blocks WHERE id = ?1",
            [ROOT_ID],
            |row| row.get(0),
        )
        .unwrap_or(false);

    if exists {
        return Ok(());
    }

    let now = crate::util::now_iso();

    conn.execute(
        "INSERT INTO blocks (
            id, parent_id, document_id, position, block_type,
            content, properties, version, status, schema_version,
            author, encrypted, created, modified
        ) VALUES (?1, ?1, ?1, ?2, ?3, X'', '{}', 1, 'normal', 1, 'system', 0, ?4, ?4)",
        rusqlite::params![
            ROOT_ID,
            "a0",
            "{\"type\":\"document\"}",
            now,
        ],
    )
    .map_err(|e| AppError::Internal(format!("创建根块失败: {}", e)))?;

    println!("🌳 全局根块 [/] 已创建 (id={})", ROOT_ID);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn init_test_db() -> Db {
        init_memory_db()
    }
}
