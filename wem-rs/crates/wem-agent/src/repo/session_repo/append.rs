//! 追加事实不变量
//!
//! 消息与历史操作是同一份事实的两半：消息给出内容，历史操作给出「视图在哪
//! 里被压缩、清空、回退」。分两次提交就会留下读到一半的历史，重放出来的视图
//! 与写入时的意图不一致。会话索引行（sessions 的标题与消息计数）也随消息一起
//! 维护，它和消息分两次提交会出现「列表里有会话、历史里没消息」的窗口。
//!
//! 事务边界：append / write_history 自带事务；append_in_transaction 与
//! write_history_in_transaction 只读写调用方交进来的连接，绝不自己提交——
//! 子 agent 出生事务（repo/agent_repo.rs 的 start_sub_agent）与认领事务
//! （recovery.rs 的 claim_pending_queued_inputs）靠这条约定把消息写进自己那笔
//! 事务里。
//!
//! 索引行缺了要建时走 recovery.rs 的 materialize（幂等 INSERT）：folder 的
//! 推导只住在那里一处，这里不再按同一套规则推第二份。

use rusqlite::{Connection, params};

use crate::agent::ledger::MessageKind;
use wem_provider::ContentBlock;

use crate::agent::ledger::{HistoryWrite, LedgerMessage};
use crate::agent::sessions::history::HistoryAction;

use super::projection::{exists, fold_entries, load_actions, load_messages};
use super::recovery::materialize;

// ─── 事件追加（唯一写入路径）───────────────────────────────────

/// 追加一条 LedgerMessage（seq 取房内 MAX+1），并同步维护会话索引。
pub fn append(
    conn: &Connection,
    agent_id: &str,
    session_id: Option<&str>,
    message: &LedgerMessage,
    now: &str,
) -> Result<i64, rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    let seq = append_in_transaction(&tx, agent_id, session_id, message, now)?;
    tx.commit()?;
    Ok(seq)
}

/// 在调用方的事务内追加 LedgerMessage；出生事务用它把登记行与首条消息一起提交。
pub(crate) fn append_in_transaction(
    conn: &Connection,
    agent_id: &str,
    session_id: Option<&str>,
    message: &LedgerMessage,
    now: &str,
) -> Result<i64, rusqlite::Error> {
    let payload = serde_json::to_string(message).unwrap_or_else(|_| "{}".into());
    // 写入时刻落在列上（消息自己不带时刻）：与历史操作行同一个钟
    let now_ms = crate::time::now_unix_ms();
    let seq: i64 = conn.query_row(
        "INSERT INTO agent_messages (agent_id, seq, type, payload, created_at, created_at_ms)
         SELECT ?1, COALESCE(MAX(seq), -1) + 1, ?2, ?3, ?4, ?5
           FROM agent_messages WHERE agent_id = ?1
         RETURNING seq",
        params![agent_id, message.kind().to_string(), payload, now, now_ms],
        |row| row.get(0),
    )?;
    if let Some(session_id) = session_id {
        // 首条用户消息即物化索引行（materialize 缺行才建，folder 从配置取一次）；
        // 其余消息只在索引行已存在时计入
        let indexed = if message.kind() == MessageKind::User {
            materialize(conn, agent_id, session_id, now)?;
            true
        } else {
            exists(conn, session_id)?
        };
        if indexed {
            if message.kind().is_history_visible() {
                let title = first_text(message);
                conn.execute(
                    "UPDATE sessions
                        SET message_count = message_count + 1, updated_at = ?2,
                            title = CASE WHEN title = '' AND ?3 != '' THEN ?3 ELSE title END
                      WHERE id = ?1",
                    params![session_id, now, title],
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

/// 写入一条 LedgerMessage 或一条辅助历史操作。两者在同一事务中提交。
pub(crate) fn write_history(
    conn: &Connection,
    agent_id: &str,
    session_id: Option<&str>,
    write: &HistoryWrite,
    now: &str,
) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    write_history_in_transaction(&tx, agent_id, session_id, write, now)?;
    tx.commit()
}

fn write_history_in_transaction(
    conn: &Connection,
    agent_id: &str,
    session_id: Option<&str>,
    write: &HistoryWrite,
    now: &str,
) -> Result<(), rusqlite::Error> {
    let now_ms = crate::time::now_unix_ms();
    match write {
        HistoryWrite::Message(message) => {
            append_in_transaction(conn, agent_id, session_id, message, now)?;
        }
        HistoryWrite::Compact {
            summary,
            replaced_messages,
        } => {
            debug_assert!(
                summary.kind() == MessageKind::Compact,
                "压缩摘要必须是 Compact 消息：重放靠种类认出压缩边界"
            );
            let summary_seq = append_in_transaction(conn, agent_id, session_id, summary, now)?;
            // 边界 = 当前视图里被取代的最后一条的 seq。视图头不一定对齐磁盘
            // 行 0（上一版压缩消息就在最前），按行号换算从第二次压缩起就会
            // 错位——重放视图取 seq，与读取侧同一套规则
            let replaced_through_seq = if *replaced_messages == 0 {
                // 只写摘要、不取代任何东西：-1 让重放全保留
                -1
            } else {
                let rows = load_messages(conn, agent_id)?;
                let actions = load_actions(conn, agent_id)?;
                fold_entries(&rows, &actions)
                    .get(*replaced_messages - 1)
                    .map(|(seq, _)| *seq)
                    .ok_or(rusqlite::Error::QueryReturnedNoRows)?
            };
            insert_action(
                conn,
                agent_id,
                summary_seq,
                &HistoryAction::Compact {
                    summary_seq,
                    replaced_through_seq,
                },
                now,
                now_ms,
            )?;
        }
        HistoryWrite::Clear => {
            insert_action(
                conn,
                agent_id,
                current_max_seq(conn, agent_id)?,
                &HistoryAction::Clear,
                now,
                now_ms,
            )?;
            touch_session(conn, session_id, now)?;
        }
        HistoryWrite::Rewind {
            target_seq,
            snapshot_point,
            reason,
            notice,
        } => {
            let at_seq = current_max_seq(conn, agent_id)?;
            insert_action(
                conn,
                agent_id,
                at_seq,
                &HistoryAction::Rewind {
                    target_seq: *target_seq,
                    snapshot_point: snapshot_point.clone(),
                    reason: reason.clone(),
                },
                now,
                now_ms,
            )?;
            append_in_transaction(conn, agent_id, session_id, notice, now)?;
        }
        HistoryWrite::RunEnded { run } => {
            insert_action(
                conn,
                agent_id,
                current_max_seq(conn, agent_id)?,
                &HistoryAction::RunEnded { run: run.clone() },
                now,
                now_ms,
            )?;
            touch_session(conn, session_id, now)?;
        }
    }
    Ok(())
}

/// 当前最大序号（没有消息是 -1）。读失败必须上抛：这个值决定 Clear/Rewind/RunEnded
/// 的边界落在哪，冒充 -1 会把一笔历史操作挪到所有消息之前。
fn current_max_seq(conn: &Connection, agent_id: &str) -> Result<i64, rusqlite::Error> {
    conn.query_row(
        "SELECT COALESCE(MAX(seq), -1) FROM agent_messages WHERE agent_id = ?1",
        [agent_id],
        |row| row.get(0),
    )
}

fn insert_action(
    conn: &Connection,
    agent_id: &str,
    at_seq: i64,
    action: &HistoryAction,
    now: &str,
    now_ms: i64,
) -> Result<(), rusqlite::Error> {
    let payload = serde_json::to_string(action).unwrap_or_else(|_| "{}".into());
    conn.execute(
        "INSERT INTO agent_history_ops
            (agent_id, seq, at_seq, type, payload, created_at, created_at_ms)
         SELECT ?1, COALESCE(MAX(seq), -1) + 1, ?2, ?3, ?4, ?5, ?6
           FROM agent_history_ops WHERE agent_id = ?1",
        params![agent_id, at_seq, action.type_name(), payload, now, now_ms],
    )?;
    Ok(())
}

fn touch_session(
    conn: &Connection,
    session_id: Option<&str>,
    now: &str,
) -> Result<(), rusqlite::Error> {
    if let Some(session_id) = session_id {
        conn.execute(
            "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
            params![session_id, now],
        )?;
    }
    Ok(())
}

/// 消息首块文本（title 派生：首条 user 消息截 80 字符）
fn first_text(msg: &LedgerMessage) -> String {
    for block in msg.content() {
        if let ContentBlock::Text { text } = block {
            let t = text.trim().replace('\n', " ");
            if !t.is_empty() {
                return crate::text::truncate_chars(&t, 80);
            }
        }
    }
    String::new()
}
