//! 追加事实不变量
//!
//! 消息与历史操作是同一份事实的两半：消息给出内容，历史操作给出「视图在哪
//! 里被压缩、清空、回退」。分两次提交就会留下读到一半的历史，重放出来的视图
//! 与写入时的意图不一致。会话索引行（sessions 的标题与消息计数）也随消息一起
//! 维护，它和消息分两次提交会出现「列表里有会话、历史里没消息」的窗口。
//!
//! 事务边界：append / write_history 自带事务；append_in_transaction 与
//! append_message_json 只写调用方交进来的事务句柄，绝不自己提交——
//! 子 agent 出生事务（repo/agent_repo.rs 的 start_sub_agent）与认领事务
//!（recovery.rs 的 claim_pending_queued_inputs）靠这条约定把消息写进自己那笔
//! 事务里。
//!
//! 索引行缺了要建时走 recovery.rs 的 materialize_in（幂等 INSERT）：folder 的
//! 推导只住在那里一处，这里不再按同一套规则推第二份。

use wem_agent_core::vocabulary::ContentBlock;
use wem_db::{Db, NewMessage, RepoError, Store};

use crate::agent::ledger::{HistoryAction, HistoryWrite, LedgerMessage, MessageKind};

use super::projection::{exists, fold_entries, load_actions, load_messages};
use super::recovery::materialize_in;

// ─── 事件追加（唯一写入路径）───────────────────────────────────

/// 追加一条消息（seq 取房内 MAX+1），并同步维护会话索引。
pub fn append(
    db: &Db,
    agent_id: &str,
    session_id: Option<&str>,
    message: &LedgerMessage,
    now: &str,
) -> Result<i64, RepoError> {
    db.transaction(|tx| append_in_transaction(tx, agent_id, session_id, message, now))
}

/// 在调用方的事务内追加一条消息；出生事务用它把登记行与首条消息一起提交。
pub(crate) fn append_in_transaction(
    store: &dyn Store,
    agent_id: &str,
    session_id: Option<&str>,
    message: &LedgerMessage,
    now: &str,
) -> Result<i64, RepoError> {
    let kind = message.kind();
    let payload = serde_json::to_string(message).unwrap_or_else(|_| "{}".into());
    append_message_json(
        store,
        agent_id,
        session_id,
        &kind.to_string(),
        &payload,
        kind.is_history_visible(),
        now,
    )
}

/// 在调用方的事务内追加一条已经序列化的消息：开启会话的消息顺带物化索引行
///（folder 从 agent 登记配置推一次），计入索引的消息顺带派生标题
pub(crate) fn append_message_json(
    store: &dyn Store,
    agent_id: &str,
    session_id: Option<&str>,
    kind: &str,
    payload: &str,
    counted: bool,
    now: &str,
) -> Result<i64, RepoError> {
    let title = if counted {
        first_text(payload)
    } else {
        String::new()
    };
    let opens_session = session_id.is_some() && kind == "user";
    let indexed = if opens_session {
        // 物化交回 folder：索引行由 append_message 一次写进去，不再分两步
        materialize_in(store, agent_id, session_id, now)?
    } else {
        None
    };
    if indexed.is_none()
        && let Some(session_id) = session_id
        && !exists(store, session_id)?
    {
        // 索引行不在也不是开启会话的消息：消息照写，索引不动
        return store.append_message(
            NewMessage {
                agent_id,
                session_id: None,
                kind,
                payload,
                title: &title,
                folder: None,
                counted,
            },
            now,
        );
    }
    store.append_message(
        NewMessage {
            agent_id,
            session_id,
            kind,
            payload,
            title: &title,
            folder: indexed.as_deref(),
            counted,
        },
        now,
    )
}

/// 写入一条消息或一条辅助历史操作。两者在同一事务中提交。
pub(crate) fn write_history(
    db: &Db,
    agent_id: &str,
    session_id: Option<&str>,
    write: &HistoryWrite,
    now: &str,
) -> Result<(), RepoError> {
    db.transaction(|tx| write_history_in_transaction(tx, agent_id, session_id, write, now))
}

fn write_history_in_transaction(
    store: &dyn Store,
    agent_id: &str,
    session_id: Option<&str>,
    write: &HistoryWrite,
    now: &str,
) -> Result<(), RepoError> {
    match write {
        HistoryWrite::Message(message) => {
            append_in_transaction(store, agent_id, session_id, message, now)?;
        }
        HistoryWrite::Compact {
            summary,
            replaced_messages,
        } => {
            debug_assert!(
                summary.kind() == MessageKind::Compact,
                "压缩摘要必须是 Compact 消息：重放靠种类认出压缩边界"
            );
            let summary_seq = append_in_transaction(store, agent_id, session_id, summary, now)?;
            // 边界 = 当前视图里被取代的最后一条的 seq。视图头不一定对齐磁盘
            // 行 0（上一版压缩消息就在最前），按行号换算从第二次压缩起就会
            // 错位——重放视图取 seq，与读取侧同一套规则
            let replaced_through_seq = if *replaced_messages == 0 {
                // 只写摘要、不取代任何东西：-1 让重放全保留
                -1
            } else {
                let rows = load_messages(store, agent_id)?;
                let actions = load_actions(store, agent_id)?;
                fold_entries(&rows, &actions)
                    .get(*replaced_messages - 1)
                    .map(|(seq, _)| *seq)
                    .ok_or_else(|| {
                        RepoError::Corrupt(format!(
                            "压缩边界落在视图之外：视图只有 {} 条，要取代 {replaced_messages} 条",
                            rows.len()
                        ))
                    })?
            };
            insert_action(
                store,
                agent_id,
                summary_seq,
                &HistoryAction::Compact {
                    summary_seq,
                    replaced_through_seq,
                },
                now,
            )?;
        }
        HistoryWrite::Clear => {
            insert_action(
                store,
                agent_id,
                current_max_seq(store, agent_id)?,
                &HistoryAction::Clear,
                now,
            )?;
            store.touch_session(session_id, now)?;
        }
        HistoryWrite::Rewind {
            target_seq,
            snapshot_point,
            reason,
            notice,
        } => {
            let at_seq = current_max_seq(store, agent_id)?;
            insert_action(
                store,
                agent_id,
                at_seq,
                &HistoryAction::Rewind {
                    target_seq: *target_seq,
                    snapshot_point: snapshot_point.clone(),
                    reason: reason.clone(),
                },
                now,
            )?;
            append_in_transaction(store, agent_id, session_id, notice, now)?;
        }
        HistoryWrite::RunEnded { run } => {
            insert_action(
                store,
                agent_id,
                current_max_seq(store, agent_id)?,
                &HistoryAction::RunEnded { run: run.clone() },
                now,
            )?;
            store.touch_session(session_id, now)?;
        }
    }
    Ok(())
}

/// 当前最大序号（没有消息是 -1）。读失败必须上抛：这个值决定 Clear/Rewind/RunEnded
/// 的边界落在哪，冒充 -1 会把一笔历史操作挪到所有消息之前。
fn current_max_seq(store: &dyn Store, agent_id: &str) -> Result<i64, RepoError> {
    Ok(store.max_message_seq(agent_id)?.unwrap_or(-1))
}

fn insert_action(
    store: &dyn Store,
    agent_id: &str,
    at_seq: i64,
    action: &HistoryAction,
    now: &str,
) -> Result<(), RepoError> {
    let payload = serde_json::to_string(action).unwrap_or_else(|_| "{}".into());
    store.insert_history_action(agent_id, at_seq, action.type_name(), &payload, now)
}

/// 消息首块文本（title 派生：首条 user 消息截 80 字符）
fn first_text(payload: &str) -> String {
    let Ok(message) = serde_json::from_str::<LedgerMessage>(payload) else {
        return String::new();
    };
    for block in message.content() {
        if let ContentBlock::Text { text } = block {
            let t = text.trim().replace('\n', " ");
            if !t.is_empty() {
                return crate::text::truncate_chars(&t, 80);
            }
        }
    }
    String::new()
}
