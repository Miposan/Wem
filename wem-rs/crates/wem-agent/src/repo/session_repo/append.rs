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

use rusqlite::{Connection, params};

use wem_protocol::agent::message::{ContentBlock, Message, MessageKind};

use crate::agent::ledger::HistoryWrite;
use crate::agent::sessions::history::HistoryAction;

use super::projection::{fold_entries, load_actions, load_messages};

// ─── 事件追加（唯一写入路径）───────────────────────────────────

/// 追加一条 Message（seq 取房内 MAX+1），并同步维护会话索引。
pub fn append(
    conn: &Connection,
    agent_id: &str,
    session_id: Option<&str>,
    message: &Message,
    now: &str,
) -> Result<i64, rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    let seq = append_in_transaction(&tx, agent_id, session_id, message, now)?;
    tx.commit()?;
    Ok(seq)
}

/// 在调用方的事务内追加 Message；出生事务用它把登记行与首条消息一起提交。
pub(crate) fn append_in_transaction(
    conn: &Connection,
    agent_id: &str,
    session_id: Option<&str>,
    message: &Message,
    now: &str,
) -> Result<i64, rusqlite::Error> {
    let payload = serde_json::to_string(message).unwrap_or_else(|_| "{}".into());
    let seq: i64 = conn.query_row(
        "INSERT INTO agent_messages (agent_id, seq, type, payload, created_at, created_at_ms)
         SELECT ?1, COALESCE(MAX(seq), -1) + 1, ?2, ?3, ?4, ?5
           FROM agent_messages WHERE agent_id = ?1
         RETURNING seq",
        params![
            agent_id,
            message.kind.to_string(),
            payload,
            now,
            message.created_at_ms
        ],
        |row| row.get(0),
    )?;
    if let Some(session_id) = session_id {
        let session_exists = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
            [session_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !session_exists && message.kind == MessageKind::User {
            let config =
                crate::repo::agent_repo::get_config_conn(conn, agent_id).unwrap_or_default();
            let folder = crate::agent::sessions::session::Session::derive_folder(&config);
            conn.execute(
                "INSERT INTO sessions (id, folder, title, message_count, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 1, ?4, ?4)",
                params![
                    session_id,
                    folder.as_deref().unwrap_or(""),
                    first_text(message),
                    now
                ],
            )?;
        } else if session_exists {
            if message.kind.is_history_visible() {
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

/// 写入一条 Message 或一条辅助历史操作。两者在同一事务中提交。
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
    let now_ms = crate::util::now_unix_ms();
    match write {
        HistoryWrite::Message(message) => {
            append_in_transaction(conn, agent_id, session_id, message, now)?;
        }
        HistoryWrite::Compact {
            summary,
            replaced_messages,
        } => {
            let mut summary = summary.clone();
            summary.kind = MessageKind::Compact;
            let summary_seq = append_in_transaction(conn, agent_id, session_id, &summary, now)?;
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
                current_max_seq(conn, agent_id),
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
            let at_seq = current_max_seq(conn, agent_id);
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
                current_max_seq(conn, agent_id),
                &HistoryAction::RunEnded { run: run.clone() },
                now,
                now_ms,
            )?;
            touch_session(conn, session_id, now)?;
        }
    }
    Ok(())
}

fn current_max_seq(conn: &Connection, agent_id: &str) -> i64 {
    conn.query_row(
        "SELECT COALESCE(MAX(seq), -1) FROM agent_messages WHERE agent_id = ?1",
        [agent_id],
        |row| row.get(0),
    )
    .unwrap_or(-1)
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
fn first_text(msg: &Message) -> String {
    for block in &msg.content {
        if let ContentBlock::Text { text } = block {
            let t = text.trim().replace('\n', " ");
            if !t.is_empty() {
                return crate::util::truncate_chars(&t, 80);
            }
        }
    }
    String::new()
}
