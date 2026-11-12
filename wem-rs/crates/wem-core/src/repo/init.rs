//! 数据库初始化
//!
//! 负责数据库的创建、建表、迁移。与运行时数据访问（repo/mod.rs）彻底分离。
//! 老 block 系统（blocks/operations/changes/snapshots/tags + 根块种子）已随
//! 「平铺存储」重构删除，新 knowledge 系统用 knowledge_documents / knowledge_blocks。

use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde::Deserialize;

use crate::agent::sessions::history::HistoryAction;
use crate::error::AppError;
use wem_protocol::message::{ContentBlock, Message, MessageKind, MessageSender};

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

    // 旧库表名迁移。新库没有旧表，失败是正常分支。
    let _ = conn.execute_batch("ALTER TABLE agent_event_logs RENAME TO agent_messages");

    migrate_session_events(conn)?;

    conn.execute_batch(schema::CREATE_AGENT_MESSAGE_LOG_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agent_messages 表失败: {}", e)))?;
    // 旧表没有毫秒时间列；迁移失败是正常的「列已存在」，随后再补索引。
    let _ = conn.execute_batch(
        "ALTER TABLE agent_messages ADD COLUMN created_at_ms INTEGER NOT NULL DEFAULT 0",
    );
    let _ = conn.execute_batch(
        "UPDATE agent_messages
            SET created_at_ms = COALESCE(CAST(strftime('%s', created_at) AS INTEGER) * 1000, 0)
          WHERE created_at_ms = 0",
    );
    for idx_sql in schema::CREATE_AGENT_MESSAGE_LOG_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 agent_messages 索引失败: {}", e)))?;
    }

    conn.execute_batch(schema::CREATE_AGENT_HISTORY_OPS_TABLE)
        .map_err(|e| AppError::Internal(format!("建 agent_history_ops 表失败: {}", e)))?;
    for idx_sql in schema::CREATE_AGENT_HISTORY_OPS_INDEXES {
        conn.execute_batch(idx_sql)
            .map_err(|e| AppError::Internal(format!("建 agent_history_ops 索引失败: {}", e)))?;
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
    migrate_message_rows(conn)?;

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
            "SELECT DISTINCT agent_id FROM agent_messages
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
                "SELECT payload FROM agent_messages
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
        "DELETE FROM agent_messages
          WHERE type IN (
            'agent_defined', 'session_meta', 'agent_config_updated',
            'agent_released', 'task_forked', 'task_settled'
          )",
    )
    .map_err(|e| AppError::Internal(format!("清理非对话事件失败: {e}")))?;
    Ok(())
}

/// 把旧消息历史中的输入账本迁到 agent_inputs。
fn migrate_agent_inputs(conn: &Connection) -> Result<(), AppError> {
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, payload, created_at, created_at_ms FROM agent_messages
              WHERE type IN ('input_enqueued', 'input_claimed')
              ORDER BY agent_id, seq",
        )
        .map_err(|e| AppError::Internal(format!("读取旧输入账本失败: {e}")))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(|e| AppError::Internal(format!("读取旧输入账本失败: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AppError::Internal(format!("读取旧输入账本失败: {e}")))?;
    drop(stmt);

    for (agent_id, payload, created_at, created_at_ms) in rows {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&payload) else {
            continue;
        };
        match value.get("type").and_then(|value| value.as_str()) {
            Some("input_enqueued") => {
                let Some(id) = value.get("id").and_then(|value| value.as_str()) else {
                    continue;
                };
                let Some(delivery) = value.get("delivery").cloned() else {
                    continue;
                };
                let Some(message) = value.get("message").cloned() else {
                    continue;
                };
                let Ok(message) = serde_json::from_value::<LegacyMessage>(message) else {
                    continue;
                };
                let delivery = serde_json::to_string(&delivery).unwrap_or_default();
                let mut message = legacy_message(message);
                message.created_at_ms = created_at_ms.max(1);
                let message = serde_json::to_string(&message).unwrap_or_else(|_| "{}".into());
                conn.execute(
                    "INSERT INTO agent_inputs (id, agent_id, delivery, message, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(id) DO UPDATE SET
                        agent_id = excluded.agent_id,
                        delivery = excluded.delivery,
                        message = excluded.message",
                    rusqlite::params![id, agent_id, delivery, message, created_at],
                )
                .map_err(|e| AppError::Internal(format!("迁移输入 {id} 失败: {e}")))?;
            }
            Some("input_claimed") => {
                let Some(ids) = value.get("ids").and_then(|value| value.as_array()) else {
                    continue;
                };
                for id in ids.iter().filter_map(|value| value.as_str()) {
                    conn.execute("DELETE FROM agent_inputs WHERE id = ?1", [id])
                        .map_err(|e| AppError::Internal(format!("迁移输入销账失败: {e}")))?;
                }
            }
            _ => {}
        }
    }
    conn.execute(
        "DELETE FROM agent_messages WHERE type IN ('input_enqueued', 'input_claimed')",
        [],
    )
    .map_err(|e| AppError::Internal(format!("清理旧输入账本失败: {e}")))?;

    // 旧 agent_inputs 行里的 message 仍是 source 字段模型；转成统一 Message。
    let rows = {
        let mut stmt = conn
            .prepare(
                "SELECT id, message,
                        COALESCE(CAST(strftime('%s', created_at) AS INTEGER) * 1000, 0)
                   FROM agent_inputs",
            )
            .map_err(|e| AppError::Internal(format!("读取旧待处理输入失败: {e}")))?;
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| AppError::Internal(format!("读取旧待处理输入失败: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AppError::Internal(format!("读取旧待处理输入失败: {e}")))?
    };
    for (id, payload, created_at_ms) in rows {
        let Ok(message) = serde_json::from_str::<LegacyMessage>(&payload) else {
            continue;
        };
        let mut message = legacy_message(message);
        message.created_at_ms = created_at_ms.max(1);
        let payload = serde_json::to_string(&message)
            .map_err(|e| AppError::Internal(format!("迁移待处理输入 {id} 失败: {e}")))?;
        conn.execute(
            "UPDATE agent_inputs SET message = ?2 WHERE id = ?1",
            rusqlite::params![id, payload],
        )
        .map_err(|e| AppError::Internal(format!("更新待处理输入 {id} 失败: {e}")))?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct LegacyMessage {
    source: String,
    content: Vec<ContentBlock>,
}

fn legacy_message(message: LegacyMessage) -> Message {
    let (kind, sender) = match message.source.as_str() {
        "user" => (MessageKind::User, MessageSender::new(MessageSender::USER)),
        "assistant" => (
            MessageKind::Assistant,
            MessageSender::new(MessageSender::ASSISTANT),
        ),
        "tool_result" => (
            MessageKind::ToolResult,
            MessageSender::new(MessageSender::TOOL),
        ),
        "environment" => (
            MessageKind::Environment,
            MessageSender::new(MessageSender::ENVIRONMENT),
        ),
        "hook" => (MessageKind::Hook, MessageSender::new(MessageSender::HOOK)),
        "sub_agent" => (MessageKind::SubAgent, MessageSender::agent("sub-agent")),
        "compact" => (
            MessageKind::Compact,
            MessageSender::new(MessageSender::SYSTEM),
        ),
        "system" | "notice" => (
            MessageKind::Notice,
            MessageSender::new(MessageSender::SYSTEM),
        ),
        custom => (MessageKind::Notice, MessageSender::new(custom)),
    };
    Message::from_parts(sender, kind, message.content)
}

fn migrate_message_rows(conn: &Connection) -> Result<(), AppError> {
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, seq, type, payload, created_at_ms FROM agent_messages
              WHERE type IN (
                'message_appended', 'conversation_compacted',
                'conversation_cleared', 'conversation_rewound', 'run_ended'
              )",
        )
        .map_err(|e| AppError::Internal(format!("读取旧对话记录失败: {e}")))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })
        .map_err(|e| AppError::Internal(format!("读取旧对话记录失败: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AppError::Internal(format!("读取旧对话记录失败: {e}")))?;
    drop(stmt);

    let tx = conn
        .unchecked_transaction()
        .map_err(|e| AppError::Internal(format!("开始旧对话迁移失败: {e}")))?;
    for (agent_id, seq, event_type, payload, created_at_ms) in rows {
        let value: serde_json::Value = serde_json::from_str(&payload)
            .map_err(|e| AppError::Internal(format!("解析旧对话记录失败: {e}")))?;
        match event_type.as_str() {
            "message_appended" => {
                let Some(raw) = value.get("message").cloned() else {
                    continue;
                };
                let raw: LegacyMessage = serde_json::from_value(raw)
                    .map_err(|e| AppError::Internal(format!("解析旧消息失败: {e}")))?;
                let mut message = legacy_message(raw);
                message.created_at_ms = created_at_ms.max(1);
                let payload = serde_json::to_string(&message)
                    .map_err(|e| AppError::Internal(format!("序列化迁移消息失败: {e}")))?;
                tx.execute(
                    "UPDATE agent_messages SET type = ?3, payload = ?4
                      WHERE agent_id = ?1 AND seq = ?2",
                    rusqlite::params![agent_id, seq, message.kind.to_string(), payload],
                )
                .map_err(|e| AppError::Internal(format!("更新迁移消息失败: {e}")))?;
            }
            "conversation_compacted" => {
                let Some(summary) = value.get("summary").cloned() else {
                    continue;
                };
                let Some(retained_tail) = value.get("retained_tail").cloned() else {
                    continue;
                };
                let Some(base_len) = value.get("base_len").and_then(|value| value.as_u64()) else {
                    continue;
                };
                let summary: LegacyMessage = serde_json::from_value(summary)
                    .map_err(|e| AppError::Internal(format!("解析旧摘要失败: {e}")))?;
                let retained_tail: Vec<LegacyMessage> = serde_json::from_value(retained_tail)
                    .map_err(|e| AppError::Internal(format!("解析旧摘要尾部失败: {e}")))?;
                let mut summary = legacy_message(summary);
                summary.kind = MessageKind::Compact;
                summary.created_at_ms = created_at_ms.max(1);
                let summary_payload = serde_json::to_string(&summary)
                    .map_err(|e| AppError::Internal(format!("序列化迁移摘要失败: {e}")))?;
                tx.execute(
                    "UPDATE agent_messages SET type = 'compact', payload = ?3
                      WHERE agent_id = ?1 AND seq = ?2",
                    rusqlite::params![agent_id, seq, summary_payload],
                )
                .map_err(|e| AppError::Internal(format!("更新迁移摘要失败: {e}")))?;
                let action = HistoryAction::Compact {
                    summary_seq: seq,
                    base_len: base_len as usize,
                    retained_tail: retained_tail.into_iter().map(legacy_message).collect(),
                };
                insert_migrated_action(&tx, &agent_id, seq, seq, &action, created_at_ms)?;
            }
            "conversation_cleared" => {
                insert_migrated_action(
                    &tx,
                    &agent_id,
                    seq,
                    seq,
                    &HistoryAction::Clear,
                    created_at_ms,
                )?;
                delete_message_row(&tx, &agent_id, seq)?;
            }
            "conversation_rewound" => {
                let Some(target_seq) = value.get("target_seq").and_then(|value| value.as_i64())
                else {
                    continue;
                };
                let snapshot_point = value
                    .get("snapshot_point")
                    .and_then(|value| value.as_str())
                    .map(str::to_string);
                let reason = value
                    .get("reason")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string();
                let action = HistoryAction::Rewind {
                    target_seq,
                    snapshot_point,
                    reason,
                };
                insert_migrated_action(&tx, &agent_id, seq, seq, &action, created_at_ms)?;
                delete_message_row(&tx, &agent_id, seq)?;
            }
            "run_ended" => {
                let Some(run) = value.get("run").cloned() else {
                    continue;
                };
                let run = serde_json::from_value(run)
                    .map_err(|e| AppError::Internal(format!("解析旧运行记录失败: {e}")))?;
                insert_migrated_action(
                    &tx,
                    &agent_id,
                    seq,
                    seq,
                    &HistoryAction::RunEnded { run },
                    created_at_ms,
                )?;
                delete_message_row(&tx, &agent_id, seq)?;
            }
            _ => {}
        }
    }
    tx.commit()
        .map_err(|e| AppError::Internal(format!("提交旧对话迁移失败: {e}")))
}

fn insert_migrated_action(
    conn: &Connection,
    agent_id: &str,
    seq: i64,
    at_seq: i64,
    action: &HistoryAction,
    created_at_ms: i64,
) -> Result<(), AppError> {
    let payload = serde_json::to_string(action)
        .map_err(|e| AppError::Internal(format!("序列化迁移操作失败: {e}")))?;
    conn.execute(
        "INSERT OR REPLACE INTO agent_history_ops
            (agent_id, seq, at_seq, type, payload, created_at, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            agent_id,
            seq,
            at_seq,
            action.type_name(),
            payload,
            crate::util::now_iso(),
            created_at_ms.max(1)
        ],
    )
    .map_err(|e| AppError::Internal(format!("插入迁移操作失败: {e}")))?;
    Ok(())
}

fn delete_message_row(conn: &Connection, agent_id: &str, seq: i64) -> Result<(), AppError> {
    conn.execute(
        "DELETE FROM agent_messages WHERE agent_id = ?1 AND seq = ?2",
        rusqlite::params![agent_id, seq],
    )
    .map_err(|e| AppError::Internal(format!("删除旧控制记录失败: {e}")))?;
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
    if !table_exists("session_events")? || table_exists("agent_messages")? {
        return Ok(());
    }

    conn.execute_batch(
        r#"
        CREATE TABLE agent_messages (
            agent_id   TEXT NOT NULL,
            seq        INTEGER NOT NULL,
            type       TEXT NOT NULL,
            payload    TEXT NOT NULL,
            created_at TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (agent_id, seq)
        );
        INSERT INTO agent_messages (agent_id, seq, type, payload, created_at, created_at_ms)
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
            created_at,
            COALESCE(CAST(strftime('%s', created_at) AS INTEGER) * 1000, 0)
        FROM session_events;
        DROP TABLE session_events;
        "#,
    )
    .map_err(|e| AppError::Internal(format!("迁移 session_events 失败: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_event_log_rows_become_messages() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE agent_event_logs (
                agent_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                type TEXT NOT NULL,
                payload TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (agent_id, seq)
            );
            INSERT INTO agent_event_logs (agent_id, seq, type, payload, created_at)
            VALUES (
                'main-s1',
                0,
                'message_appended',
                '{"type":"message_appended","message":{"source":"user","content":[{"type":"text","text":"hello"}]}}',
                '2026-11-12T00:00:00Z'
            );
            INSERT INTO agent_event_logs (agent_id, seq, type, payload, created_at)
            VALUES (
                'main-s1',
                1,
                'conversation_cleared',
                '{"type":"conversation_cleared"}',
                '2026-11-12T00:00:01Z'
            );
            "#,
        )
        .unwrap();

        init_connection(&conn, false).unwrap();

        let payload: String = conn
            .query_row(
                "SELECT payload FROM agent_messages WHERE agent_id = 'main-s1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let message: Message = serde_json::from_str(&payload).unwrap();
        assert_eq!(message.kind, MessageKind::User);
        assert_eq!(message.sender.as_str(), MessageSender::USER);
        assert!(message.created_at_ms > 0);
        let actions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM agent_history_ops WHERE agent_id = 'main-s1' AND type = 'clear'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actions, 1);
        assert!(!conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'agent_event_logs')",
                [],
                |row| row.get::<_, bool>(0)
            )
            .unwrap()
        );
    }
}
