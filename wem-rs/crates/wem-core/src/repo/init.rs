//! 数据库初始化
//!
//! 负责数据库的创建、建表、迁移。与运行时数据访问（repo/mod.rs）彻底分离。
//! 老 block 系统（blocks/operations/changes/snapshots/tags + 根块种子）已随
//! 「平铺存储」重构删除，新 knowledge 系统用 knowledge_documents / knowledge_blocks。

use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use crate::error::AppError;

use super::schema;

/// 数据库连接的线程安全包装
pub type Db = Arc<Mutex<Connection>>;

/// 获取数据库锁，自动恢复被毒化的 Mutex
///
/// 如果某个线程在持有锁期间 panic，Mutex 会被标记为"毒化"，
/// 后续 .lock().unwrap() 会 panic。这里恢复毒化锁以保证服务可用。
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

    let conn =
        Connection::open(path).map_err(|e| AppError::Internal(format!("打开数据库失败: {}", e)))?;

    init_connection(&conn, true)?;

    // 静默模式（脚本场景）：不打印启动日志
    if std::env::var("WEM_QUIET").is_err() {
        println!("📦 数据库初始化完成: {}", path);
    }
    Ok(Arc::new(Mutex::new(conn)))
}

/// 创建内存数据库（测试用）
pub fn init_memory_db() -> Db {
    let conn = Connection::open_in_memory().expect("内存数据库创建失败");

    init_connection(&conn, false).expect("初始化内存数据库失败");

    Arc::new(Mutex::new(conn))
}

/// 对单个连接执行完整的初始化流程：PRAGMA → 建表 → 建索引 → 迁移。
/// enable_pragmas: 文件数据库开启 WAL 等优化，内存数据库跳过。
fn init_connection(conn: &Connection, enable_pragmas: bool) -> Result<(), AppError> {
    if enable_pragmas {
        conn.execute_batch(schema::PRAGMAS)
            .map_err(|e| AppError::Internal(format!("设置 PRAGMA 失败: {}", e)))?;
    }

    // ─── Session 会话模型表（索引 + 事件流本体 + 成员）──────

    conn.execute_batch(schema::CREATE_SESSIONS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 sessions 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_SESSIONS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 sessions 索引失败: {}", e)))?;
    }

    migrate_session_events(conn)?;

    conn.execute_batch(schema::CREATE_AGENT_EVENT_LOGS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agent_event_logs 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_AGENT_EVENT_LOGS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 agent_event_logs 索引失败: {}", e)))?;
    }

    // ─── agent 后台任务登记表 ─────────────────────────────────

    conn.execute_batch(schema::CREATE_BACKGROUND_TASKS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 background_tasks 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_BACKGROUND_TASKS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 background_tasks 索引失败: {}", e)))?;
    }
    // 迁移：早期表没有 origin_agent。旧后台任务默认归 main。
    let _ = conn.execute_batch(
        "ALTER TABLE background_tasks ADD COLUMN origin_agent TEXT NOT NULL DEFAULT 'main'",
    );

    // ─── 子 agent：登记（执行流走 session_events，不单开表）────

    conn.execute_batch(schema::CREATE_AGENTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agents 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_AGENTS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 agents 索引失败: {}", e)))?;
    }
    // 迁移：早期 agents 表无 name 列。ADD COLUMN 非幂等，重复执行抛
    // 「duplicate column」——预期错误，忽略即可（新库已在建表语句里带 name）
    let _ = conn.execute_batch("ALTER TABLE agents ADD COLUMN name TEXT NOT NULL DEFAULT ''");

    // ─── knowledge 系统表（SQLite 主存储）────────────────────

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
    conn.execute_batch(schema::CREATE_KNOWLEDGE_FTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 knowledge FTS 表失败: {}", e)))?;

    Ok(())
}

fn migrate_session_events(conn: &Connection) -> Result<(), AppError> {
    let table_exists = |name: &str| -> Result<bool, AppError> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .map(|exists| exists != 0)
        .map_err(|e| AppError::Internal(format!("检查 {name} 表失败: {e}")))
    };
    if !table_exists("session_events")? || table_exists("agent_event_logs")? {
        return Ok(());
    }

    conn.execute_batch(
        r#"
        CREATE TABLE agent_event_logs (
            agent_id   TEXT NOT NULL,
            seq        INTEGER NOT NULL,
            type       TEXT NOT NULL,
            payload    TEXT NOT NULL,
            created_at TEXT NOT NULL,
            PRIMARY KEY (agent_id, seq)
        );
        INSERT INTO agent_event_logs (agent_id, seq, type, payload, created_at)
        SELECT
            CASE WHEN session_id IN (SELECT id FROM sessions)
                 THEN 'main-' || session_id
                 ELSE session_id
            END,
            seq,
            CASE type
                WHEN 'session_meta' THEN 'agent_defined'
                WHEN 'message' THEN 'message_appended'
                WHEN 'compact_boundary' THEN 'conversation_compacted'
                WHEN 'cleared' THEN 'conversation_cleared'
                WHEN 'rewound' THEN 'conversation_rewound'
                WHEN 'input_queued' THEN 'input_enqueued'
                ELSE type
            END,
            data,
            created_at
        FROM session_events;
        DROP TABLE session_events;
        "#,
    )
    .map_err(|e| AppError::Internal(format!("迁移 session_events 失败: {e}")))?;
    Ok(())
}
