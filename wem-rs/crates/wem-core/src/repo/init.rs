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

    conn.execute_batch(schema::CREATE_AGENT_INPUTS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agent_inputs 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_AGENT_INPUTS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 agent_inputs 索引失败: {}", e)))?;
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
    let _ = conn.execute_batch("ALTER TABLE agents ADD COLUMN kind TEXT NOT NULL DEFAULT 'sub'");
    let _ = conn.execute_batch("ALTER TABLE agents ADD COLUMN config TEXT NOT NULL DEFAULT '{}'");
    let _ = conn.execute_batch(
        "ALTER TABLE agents ADD COLUMN updated_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00Z'",
    );
    backfill_agent_state(conn)?;
    migrate_agent_inputs(conn)?;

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

/// 把旧日志中的配置事实回填到 agents 当前状态，然后清理非对话事件。
fn backfill_agent_state(conn: &Connection) -> Result<(), AppError> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT agent_id FROM agent_event_logs
              WHERE type IN ('agent_defined', 'session_meta', 'agent_config_updated')",
        )
        .map_err(|e| AppError::Internal(format!("读取旧 Agent 配置失败: {e}")))?;
    let agent_ids = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| AppError::Internal(format!("读取旧 Agent 配置失败: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AppError::Internal(format!("读取旧 Agent 配置失败: {e}")))?;
    drop(stmt);

    for agent_id in agent_ids {
        let payload = conn
            .query_row(
                "SELECT payload FROM agent_event_logs
                  WHERE agent_id = ?1
                    AND type IN ('agent_defined', 'session_meta', 'agent_config_updated')
                  ORDER BY seq DESC LIMIT 1",
                [&agent_id],
                |row| row.get::<_, String>(0),
            )
            .map_err(|e| AppError::Internal(format!("读取 Agent {agent_id} 配置失败: {e}")))?;
        let value: serde_json::Value = serde_json::from_str(&payload)
            .map_err(|e| AppError::Internal(format!("解析 Agent {agent_id} 配置失败: {e}")))?;
        let config_value = value.get("config").or_else(|| value.get("main_agent"));
        let config = config_value
            .and_then(|value| {
                serde_json::from_value::<wem_protocol::session::AgentConfig>(value.clone()).ok()
            })
            .unwrap_or_default();
        let session_id =
            if let Some(id) = agent_id.strip_prefix(wem_protocol::session::MAIN_AGENT_KEY_PREFIX) {
                id.to_string()
            } else {
                conn.query_row(
                    "SELECT origin_session FROM agents WHERE id = ?1",
                    [&agent_id],
                    |row| row.get::<_, String>(0),
                )
                .unwrap_or_default()
            };
        let payload = serde_json::to_string(&config).unwrap_or_else(|_| "{}".into());
        let now = crate::util::now_iso();
        if agent_id.starts_with("main-") {
            conn.execute(
                "INSERT INTO agents (
                    id, origin_session, parent, kind, name, summary, status,
                    config, started_at, updated_at
                 ) VALUES (?1, ?2, '', 'main', 'main', '', 'idle', ?3, ?4, ?4)
                 ON CONFLICT(id) DO UPDATE SET
                    kind = 'main',
                    config = excluded.config,
                    updated_at = excluded.updated_at",
                rusqlite::params![agent_id, session_id, payload, now],
            )
            .map_err(|e| AppError::Internal(format!("回填主 Agent {agent_id} 状态失败: {e}")))?;
        } else {
            conn.execute(
                "UPDATE agents SET config = ?2, updated_at = ?3 WHERE id = ?1",
                rusqlite::params![agent_id, payload, now],
            )
            .map_err(|e| AppError::Internal(format!("回填子 Agent {agent_id} 配置失败: {e}")))?;
        }
    }

    conn.execute_batch(
        "DELETE FROM agent_event_logs
          WHERE type IN (
            'agent_defined', 'session_meta', 'agent_config_updated',
            'agent_released', 'task_forked', 'task_settled'
          )",
    )
    .map_err(|e| AppError::Internal(format!("清理非对话事件失败: {e}")))?;
    Ok(())
}

/// 把旧对话日志中的输入账本迁到 agent_inputs。
fn migrate_agent_inputs(conn: &Connection) -> Result<(), AppError> {
    use crate::agent::sessions::events::HistoryEvent;

    let mut stmt = conn
        .prepare(
            "SELECT agent_id, payload FROM agent_event_logs
              WHERE type IN ('input_enqueued', 'input_claimed')
              ORDER BY agent_id, seq",
        )
        .map_err(|e| AppError::Internal(format!("读取旧输入账本失败: {e}")))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| AppError::Internal(format!("读取旧输入账本失败: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AppError::Internal(format!("读取旧输入账本失败: {e}")))?;
    drop(stmt);

    for (agent_id, payload) in rows {
        let Ok(event) = serde_json::from_str::<HistoryEvent>(&payload) else {
            continue;
        };
        match event {
            HistoryEvent::InputEnqueued {
                id,
                delivery,
                message,
            } => {
                let delivery = serde_json::to_string(&delivery).unwrap_or_default();
                let message = serde_json::to_string(&message).unwrap_or_else(|_| "{}".into());
                conn.execute(
                    "INSERT INTO agent_inputs (id, agent_id, delivery, message, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(id) DO UPDATE SET
                        agent_id = excluded.agent_id,
                        delivery = excluded.delivery,
                        message = excluded.message",
                    rusqlite::params![id, agent_id, delivery, message, crate::util::now_iso()],
                )
                .map_err(|e| AppError::Internal(format!("迁移输入 {id} 失败: {e}")))?;
            }
            HistoryEvent::InputClaimed { ids } => {
                for id in ids {
                    conn.execute("DELETE FROM agent_inputs WHERE id = ?1", [id])
                        .map_err(|e| AppError::Internal(format!("迁移输入销账失败: {e}")))?;
                }
            }
            _ => {}
        }
    }
    conn.execute(
        "DELETE FROM agent_event_logs WHERE type IN ('input_enqueued', 'input_claimed')",
        [],
    )
    .map_err(|e| AppError::Internal(format!("清理旧输入账本失败: {e}")))?;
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
