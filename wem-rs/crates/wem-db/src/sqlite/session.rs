//! 会话事实面的 SQL：消息日志、历史操作、排队输入、会话索引、一次销毁。
//! 事务边界由上层编排（SqliteDb::transaction），只有销毁自带一笔。

use rusqlite::{Connection, OptionalExtension, params};

use crate::RepoError;
use crate::rows::{FolderRow, HistoryActionRow, InputRow, MessageRow, SessionRow};
use crate::store::{InputWrite, NewMessage};

/// 追加一条消息（seq 取房内 MAX+1），并同步维护会话索引。写入时刻落在列上
///（消息自己不带时刻）：与历史操作行同一个钟
pub(super) fn append_message(
    conn: &Connection,
    message: NewMessage<'_>,
    now: &str,
) -> Result<i64, RepoError> {
    let now_ms = crate::now_unix_ms();
    let seq: i64 = conn.query_row(
        "INSERT INTO agent_messages (agent_id, seq, type, payload, created_at, created_at_ms)
         SELECT ?1, COALESCE(MAX(seq), -1) + 1, ?2, ?3, ?4, ?5
           FROM agent_messages WHERE agent_id = ?1
         RETURNING seq",
        params![message.agent_id, message.kind, message.payload, now, now_ms],
        |row| row.get(0),
    )?;
    if let Some(session_id) = message.session_id {
        // 开启会话的消息物化索引行（缺行才建）；其余消息只在索引行已存在时计入
        let indexed = if let Some(folder) = message.folder {
            materialize_session(conn, session_id, folder, now)?;
            true
        } else {
            session_exists(conn, session_id)?
        };
        if indexed {
            if message.counted {
                conn.execute(
                    "UPDATE sessions
                        SET message_count = message_count + 1, updated_at = ?2,
                            title = CASE WHEN title = '' AND ?3 != '' THEN ?3 ELSE title END
                      WHERE id = ?1",
                    params![session_id, now, message.title],
                )?;
            } else {
                conn.execute(
                    "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
                    params![session_id, now],
                )?;
            }
        }
    }
    Ok(seq)
}

pub(super) fn insert_history_action(
    conn: &Connection,
    agent_id: &str,
    at_seq: i64,
    type_name: &str,
    payload: &str,
    now: &str,
) -> Result<(), RepoError> {
    let now_ms = crate::now_unix_ms();
    conn.execute(
        "INSERT INTO agent_history_ops
            (agent_id, seq, at_seq, type, payload, created_at, created_at_ms)
         SELECT ?1, COALESCE(MAX(seq), -1) + 1, ?2, ?3, ?4, ?5, ?6
           FROM agent_history_ops WHERE agent_id = ?1",
        params![agent_id, at_seq, type_name, payload, now, now_ms],
    )?;
    Ok(())
}

/// 建会话索引行：缺行才建（ON CONFLICT DO NOTHING），已有行一个字节都不动。
/// 这是 sessions.folder 唯一的建行处：folder 只在建行那一刻由调用方推一次
pub(super) fn materialize_session(
    conn: &Connection,
    session_id: &str,
    folder: &str,
    now: &str,
) -> Result<(), RepoError> {
    conn.execute(
        "INSERT INTO sessions (id, folder, title, message_count, created_at, updated_at)
         VALUES (?1, ?2, '', 0, ?3, ?3)
         ON CONFLICT(id) DO NOTHING",
        params![session_id, folder, now],
    )?;
    Ok(())
}

pub(super) fn touch_session(
    conn: &Connection,
    session_id: Option<&str>,
    now: &str,
) -> Result<(), RepoError> {
    if let Some(session_id) = session_id {
        conn.execute(
            "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
            params![session_id, now],
        )?;
    }
    Ok(())
}

/// 待处理输入进入/离开队列。队列是辅助存储，不写入消息历史
pub(super) fn write_input(
    conn: &Connection,
    agent_id: &str,
    write: InputWrite<'_>,
    now: &str,
) -> Result<(), RepoError> {
    match write {
        InputWrite::Enqueue {
            id,
            delivery,
            payload,
        } => {
            conn.execute(
                "INSERT INTO agent_inputs (id, agent_id, delivery, message, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                    agent_id = excluded.agent_id,
                    delivery = excluded.delivery,
                    message = excluded.message",
                params![id, agent_id, delivery, payload, now],
            )?;
        }
        InputWrite::Claim { ids } => {
            for id in ids {
                conn.execute("DELETE FROM agent_inputs WHERE id = ?1", [id])?;
            }
        }
    }
    Ok(())
}

pub(super) fn pending_inputs(
    conn: &Connection,
    agent_id: &str,
) -> Result<Vec<InputRow>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT id, message FROM agent_inputs
          WHERE agent_id = ?1 ORDER BY rowid",
    )?;
    let rows = stmt.query_map(params![agent_id], |row| {
        Ok(InputRow {
            id: row.get::<_, String>(0)?,
            payload: row.get::<_, String>(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(super) fn messages_after(
    conn: &Connection,
    agent_id: &str,
    after_seq: i64,
) -> Result<Vec<MessageRow>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT seq, created_at, created_at_ms, payload FROM agent_messages
         WHERE agent_id = ?1 AND seq > ?2 ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![agent_id, after_seq], message_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// 最近 limit 条带工具块的消息（assistant 的 tool_use、tool_result 的结果），新的在前
pub(super) fn recent_tool_calls(
    conn: &Connection,
    agent_id: &str,
    limit: usize,
) -> Result<Vec<MessageRow>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT seq, created_at, created_at_ms, payload FROM agent_messages
         WHERE agent_id = ?1 AND type IN ('assistant', 'tool_result')
         ORDER BY seq DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![agent_id, limit as i64], message_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn message_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRow> {
    Ok(MessageRow {
        seq: row.get(0)?,
        created_at: row.get(1)?,
        created_at_ms: row.get(2)?,
        payload: row.get(3)?,
    })
}

pub(super) fn history_actions(
    conn: &Connection,
    agent_id: &str,
) -> Result<Vec<HistoryActionRow>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT seq, at_seq, payload FROM agent_history_ops
          WHERE agent_id = ?1 ORDER BY at_seq, seq",
    )?;
    let rows = stmt.query_map(params![agent_id], |row| {
        Ok(HistoryActionRow {
            seq: row.get(0)?,
            at_seq: row.get(1)?,
            payload: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(super) fn history_action_payloads_since(
    conn: &Connection,
    agent_id: &str,
    from_at_seq: i64,
) -> Result<Vec<String>, RepoError> {
    let mut stmt =
        conn.prepare("SELECT payload FROM agent_history_ops WHERE agent_id = ?1 AND at_seq >= ?2")?;
    let rows = stmt.query_map(params![agent_id, from_at_seq], |row| {
        row.get::<_, String>(0)
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// 消息历史是否存在——索引行缺失但消息在的孤儿会话恢复用
pub(super) fn has_messages(conn: &Connection, agent_id: &str) -> Result<bool, RepoError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_messages WHERE agent_id = ?1)",
        [agent_id],
        |row| row.get::<_, bool>(0),
    )?)
}

/// 最大的消息序号。没有消息是 None 而非 0——seq 0 就是第一条消息
pub(super) fn max_message_seq(conn: &Connection, agent_id: &str) -> Result<Option<i64>, RepoError> {
    Ok(conn.query_row(
        "SELECT MAX(seq) FROM agent_messages WHERE agent_id = ?1",
        [agent_id],
        |row| row.get::<_, Option<i64>>(0),
    )?)
}

/// 索引行是否存在（= 会话在列表里有条目）
pub(super) fn session_exists(conn: &Connection, session_id: &str) -> Result<bool, RepoError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
        params![session_id],
        |row| row.get(0),
    )?)
}

/// 会话归属的权威读点：sessions.folder 原样交回（空串 = 全局会话）。没有索引行是 None
pub(super) fn session_folder(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<String>, RepoError> {
    let folder: Option<String> = conn
        .query_row(
            "SELECT folder FROM sessions WHERE id = ?1",
            params![session_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(folder)
}

/// 会话索引行（按 updated_at DESC；folder 过滤：None = 全部）
pub(super) fn sessions(
    conn: &Connection,
    folder: Option<&str>,
) -> Result<Vec<SessionRow>, RepoError> {
    const SELECT: &str = "SELECT id, folder, title, message_count, updated_at FROM sessions";
    let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<SessionRow> {
        Ok(SessionRow {
            id: row.get(0)?,
            folder: row.get(1)?,
            title: row.get(2)?,
            message_count: row.get(3)?,
            updated_at: row.get(4)?,
        })
    };
    match folder {
        Some(w) => {
            let sql = format!("{SELECT} WHERE folder = ?1 ORDER BY updated_at DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([w], map_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        }
        None => {
            let sql = format!("{SELECT} ORDER BY updated_at DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        }
    }
}

/// 文件夹聚合：distinct folder + 会话数 + 最近活跃，按活跃倒序。
/// 全局会话（folder 为空串）不参与——文件夹 = 有归属目录的会话活动
pub(super) fn folders(conn: &Connection) -> Result<Vec<FolderRow>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT folder, COUNT(*), MAX(updated_at) FROM sessions \
         WHERE folder != '' GROUP BY folder ORDER BY MAX(updated_at) DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(FolderRow {
            folder: row.get(0)?,
            session_count: row.get(1)?,
            last_active: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

// ─── 会话销毁 ────────────────────────────────────────────────────

/// 一张要清空的表凭什么归到会话上。
enum SessionFactOwner {
    /// 按 agent 归属：调用方给的 agent 列表 + 库里登记着本会话的子 agent
    Agents,
    /// 会话自己的一行，按给定列名定位（列名是本模块的常量，拼进 SQL 没有注入面）
    Session(&'static str),
}

struct SessionFactTable {
    table: &'static str,
    owner: SessionFactOwner,
}

/// 会话事实面的全部表，顺序即执行顺序。
///
/// 顺序不是装饰：按 agent 归属的三张表要先删，子 agent 的 id 只从 agents 表查
/// 得到，agents 删早了那些子 agent 的消息就成了读不到的孤儿行；sessions 索引行
/// 是「会话还在」的判据，最后删。加表只改这里——用例按同一份清单逐张断言无残留。
const SESSION_FACT_TABLES: &[SessionFactTable] = &[
    SessionFactTable {
        table: "agent_messages",
        owner: SessionFactOwner::Agents,
    },
    SessionFactTable {
        table: "agent_history_ops",
        owner: SessionFactOwner::Agents,
    },
    SessionFactTable {
        table: "agent_inputs",
        owner: SessionFactOwner::Agents,
    },
    SessionFactTable {
        table: "agents",
        owner: SessionFactOwner::Session("origin_session"),
    },
    SessionFactTable {
        table: "background_tasks",
        owner: SessionFactOwner::Session("origin_session"),
    },
    SessionFactTable {
        table: "sessions",
        owner: SessionFactOwner::Session("id"),
    },
];

/// 会话销毁的事实面一次删除。要么全在要么全不在；文件目录由上层在事务成功后再清理
pub(super) fn delete_session_facts(
    conn: &Connection,
    session_id: &str,
    agent_ids: &[String],
) -> Result<(), RepoError> {
    let tx = conn.unchecked_transaction()?;
    for fact in SESSION_FACT_TABLES {
        match &fact.owner {
            SessionFactOwner::Agents => {
                // 两段都要：内存里已知的成员（可能已从 agents 表释放）按 id 清，
                // 库里登记着归属本会话的子 agent 走子查询
                for agent_id in agent_ids {
                    tx.execute(
                        &format!("DELETE FROM {} WHERE agent_id = ?1", fact.table),
                        [agent_id],
                    )?;
                }
                tx.execute(
                    &format!(
                        "DELETE FROM {} WHERE agent_id IN
                          (SELECT id FROM agents WHERE origin_session = ?1)",
                        fact.table
                    ),
                    [session_id],
                )?;
            }
            SessionFactOwner::Session(column) => {
                tx.execute(
                    &format!("DELETE FROM {} WHERE {} = ?1", fact.table, column),
                    [session_id],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}
