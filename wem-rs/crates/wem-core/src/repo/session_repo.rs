//! Session 数据访问层
//!
//! 消息历史（agent_messages）与待处理输入（agent_inputs）的数据访问层。
//! 旧的 agent_sessions 全量重写模式已随 Session 模型退役。

use rusqlite::{Connection, params};

use wem_protocol::message::{ContentBlock, Message, MessageKind};
use wem_protocol::session::{
    AgentHistoryEntry, AgentHistoryPage, RewindPoint, RewindPointKind, SessionSummary,
};

use crate::agent::sessions::history::{HistoryAction, HistoryActionRow, HistoryWrite};
use crate::agent::sessions::input_commands::InputCommand;

/// 一条持久化的 Message 及其存储位置。
#[derive(Clone)]
pub struct MessageRow {
    pub seq: i64,
    pub created_at: String,
    pub message: Message,
}

// ─── 物化（首条用户消息时落盘）─────────────────────────────────

/// 物化会话：从 Agent 当前配置取 workspace，建立列表索引行。
pub fn materialize(
    conn: &Connection,
    agent_id: &str,
    session_id: &str,
    now: &str,
) -> Result<(), rusqlite::Error> {
    let config = crate::repo::agent_repo::get_config_conn(conn, agent_id).unwrap_or_default();
    let workspace = crate::agent::sessions::session::Session::derive_workspace(&config);
    conn.execute(
        "INSERT INTO sessions (id, workspace, title, message_count, created_at, updated_at)
         VALUES (?1, ?2, '', 0, ?3, ?3)",
        params![session_id, workspace.as_deref().unwrap_or(""), now],
    )?;
    Ok(())
}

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
            let workspace = crate::agent::sessions::session::Session::derive_workspace(&config);
            conn.execute(
                "INSERT INTO sessions (id, workspace, title, message_count, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 1, ?4, ?4)",
                params![
                    session_id,
                    workspace.as_deref().unwrap_or(""),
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
pub fn write_history(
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

/// 待处理输入进入/离开队列。队列是辅助存储，不写入 Message 历史。
pub fn write_input(
    conn: &Connection,
    agent_id: &str,
    command: &InputCommand,
    now: &str,
) -> Result<(), rusqlite::Error> {
    match command {
        InputCommand::Enqueue {
            id,
            delivery,
            message,
        } => {
            let delivery = serde_json::to_string(delivery).unwrap_or_default();
            let message = serde_json::to_string(message).unwrap_or_else(|_| "{}".into());
            conn.execute(
                "INSERT INTO agent_inputs (id, agent_id, delivery, message, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                    agent_id = excluded.agent_id,
                    delivery = excluded.delivery,
                    message = excluded.message",
                params![id, agent_id, delivery, message, now],
            )?;
        }
        InputCommand::Claim { ids } => {
            for id in ids {
                conn.execute("DELETE FROM agent_inputs WHERE id = ?1", [id])?;
            }
        }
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

// ─── 读取与派生 ──────────────────────────────────────────────────

/// 读全部 Message（按 seq 升序；坏行容错跳过）
pub fn load_messages(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<MessageRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT seq, created_at, payload FROM agent_messages
         WHERE agent_id = ?1 ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![session_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (seq, created_at, payload) = r?;
        // 损坏行要告警。静默跳过会留下孤儿 tool_use（协议 400）且无从排查
        match serde_json::from_str::<Message>(&payload) {
            Ok(message) => out.push(MessageRow {
                seq,
                created_at,
                message,
            }),
            Err(e) => {
                tracing::warn!(seq, error = %e, "session Message 反序列化失败，已跳过（旧数据或损坏行）")
            }
        }
    }
    Ok(out)
}

pub fn load_actions(
    conn: &Connection,
    agent_id: &str,
) -> Result<Vec<HistoryActionRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT seq, at_seq, payload FROM agent_history_ops
          WHERE agent_id = ?1 ORDER BY at_seq, seq",
    )?;
    let rows = stmt.query_map(params![agent_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (seq, at_seq, payload) = row?;
        match serde_json::from_str::<HistoryAction>(&payload) {
            Ok(action) => out.push(HistoryActionRow {
                seq,
                at_seq,
                action,
            }),
            Err(error) => tracing::warn!(seq, %error, "历史操作反序列化失败，已跳过"),
        }
    }
    Ok(out)
}

/// 按 UTC Unix 毫秒范围读取 Message；左闭右开，`created_at_ms` 有索引。
pub fn messages_between(
    conn: &Connection,
    agent_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> Result<Vec<Message>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT payload FROM agent_messages
          WHERE agent_id = ?1 AND created_at_ms >= ?2 AND created_at_ms < ?3
          ORDER BY seq",
    )?;
    let payloads = stmt.query_map(params![agent_id, start_ms, end_ms], |row| {
        row.get::<_, String>(0)
    })?;
    let mut out = Vec::new();
    for payload in payloads {
        match serde_json::from_str::<Message>(&payload?) {
            Ok(message) => out.push(message),
            Err(error) => tracing::warn!(error = %error, "Message 时间范围反序列化失败"),
        }
    }
    Ok(out)
}

/// 读 Message 尾部 N 条（历史与任务输出用；seq 降序取再翻回升序）。
/// 子 agent 的流也用本函数——session_id 传 agent_id
pub fn tail_messages(conn: &Connection, session_id: &str, n: usize) -> Vec<Message> {
    let mut stmt = match conn.prepare(
        "SELECT payload FROM agent_messages WHERE agent_id = ?1 ORDER BY seq DESC LIMIT ?2",
    ) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("事件流尾部读取失败: {e}");
            return Vec::new();
        }
    };
    let rows = stmt.query_map(params![session_id, n as i64], |row| row.get::<_, String>(0));
    let datas = match rows {
        Ok(rows) => rows.flatten().collect::<Vec<_>>(),
        Err(e) => {
            tracing::warn!("事件流尾部读取失败: {e}");
            return Vec::new();
        }
    };
    datas
        .into_iter()
        .rev()
        .filter_map(|d| {
            serde_json::from_str(&d)
                .map_err(|e| tracing::warn!("Message 反序列化失败: {e}"))
                .ok()
        })
        .collect()
}

/// 判断 restore intent 对应的回退边界是否已经提交。恢复意向记录了操作前
/// 的最大 seq，用它排除历史上同 target_seq 的旧回退。
pub fn rewind_committed_after(
    conn: &Connection,
    agent_id: &str,
    target_seq: i64,
    before_seq: i64,
) -> Result<bool, rusqlite::Error> {
    let mut stmt =
        conn.prepare("SELECT payload FROM agent_history_ops WHERE agent_id = ?1 AND at_seq >= ?2")?;
    let payloads = stmt.query_map(params![agent_id, before_seq], |row| row.get::<_, String>(0))?;
    for payload in payloads {
        let Ok(action) = serde_json::from_str::<HistoryAction>(&payload?) else {
            continue;
        };
        if matches!(
            action,
            HistoryAction::Rewind {
                target_seq: event_seq,
                ..
            } if event_seq == target_seq
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 消息历史是否存在——索引行缺失但消息在的孤儿会话恢复用。
pub fn has_messages(conn: &Connection, session_id: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_messages WHERE agent_id = ?1)",
        [session_id],
        |row| row.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

/// 最大的消息序号（rewind 边界校验用）。
pub fn max_seq(conn: &Connection, session_id: &str) -> Option<i64> {
    conn.query_row(
        "SELECT MAX(seq) FROM agent_messages WHERE agent_id = ?1",
        [session_id],
        |row| row.get::<_, Option<i64>>(0),
    )
    .ok()
    .flatten()
}

/// 未消费的排队输入（崩溃恢复重投用）。
pub fn pending_queued_inputs(conn: &Connection, session_id: &str) -> Vec<(String, Message)> {
    let mut stmt = match conn.prepare(
        "SELECT id, message FROM agent_inputs
          WHERE agent_id = ?1 ORDER BY rowid",
    ) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("排队输入读取失败: {e}");
            return Vec::new();
        }
    };
    let rows = stmt.query_map(params![session_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    });
    let rows = match rows {
        Ok(rows) => rows.flatten().collect::<Vec<_>>(),
        Err(e) => {
            tracing::warn!("排队输入读取失败: {e}");
            return Vec::new();
        }
    };
    rows.into_iter()
        .filter_map(|(id, message)| {
            serde_json::from_str::<Message>(&message)
                .ok()
                .map(|message| (id, message))
        })
        .collect()
}

/// 把未消费输入原样转成正式消息并销账：读账本、追加消息、更新会话索引和
/// 删除账本行在同一个 SQLite 事务里完成。并发装载或中途崩溃都不会重投两次。
pub fn claim_pending_queued_inputs(
    conn: &Connection,
    agent_id: &str,
    session_id: &str,
    now: &str,
) -> Result<Vec<Message>, String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let pending = {
        let mut stmt = tx
            .prepare(
                "SELECT id, message FROM agent_inputs
                  WHERE agent_id = ?1 ORDER BY rowid",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![agent_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows.into_iter()
            .map(|(id, payload)| -> Result<(String, Message), String> {
                let message = serde_json::from_str::<Message>(&payload)
                    .map_err(|e| format!("解析排队输入 {id} 失败: {e}"))?;
                Ok((id, message))
            })
            .collect::<Result<Vec<_>, String>>()?
    };
    if pending.is_empty() {
        return Ok(Vec::new());
    }

    for (_, message) in &pending {
        let payload = serde_json::to_string(message).map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO agent_messages (agent_id, seq, type, payload, created_at, created_at_ms)
             SELECT ?1, COALESCE(MAX(seq), -1) + 1, ?2, ?3, ?4, ?5
               FROM agent_messages WHERE agent_id = ?1",
            params![
                agent_id,
                message.kind.to_string(),
                payload,
                now,
                message.created_at_ms
            ],
        )
        .map_err(|e| e.to_string())?;

        let session_exists = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
                [session_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|e| e.to_string())?;
        let title = first_text(message);
        if !session_exists && message.kind == MessageKind::User {
            let config =
                crate::repo::agent_repo::get_config_conn(&tx, agent_id).unwrap_or_default();
            let workspace = crate::agent::sessions::session::Session::derive_workspace(&config);
            tx.execute(
                "INSERT INTO sessions (id, workspace, title, message_count, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 1, ?4, ?4)",
                params![session_id, workspace.as_deref().unwrap_or(""), title, now],
            )
            .map_err(|e| e.to_string())?;
        } else if session_exists {
            tx.execute(
                "UPDATE sessions
                    SET message_count = message_count + 1, updated_at = ?2,
                        title = CASE WHEN title = '' AND ?3 != '' THEN ?3 ELSE title END
                  WHERE id = ?1",
                params![session_id, now, title],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    for (id, _) in &pending {
        tx.execute("DELETE FROM agent_inputs WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(pending.into_iter().map(|(_, message)| message).collect())
}

/// 读消息事件（展示用：只取 Message 事件，按 seq 升序分页）。offset 从 0 起。
/// 不折叠压缩/清空边界——展示要的是原始历史，不是发给模型的视图；但对话回退
/// （Rewound）要截断：回退掉的消息不再出现在当前对话里，旧行仍保留在盘上。
pub fn display_messages(
    conn: &Connection,
    session_id: &str,
    offset: i64,
    limit: i64,
) -> Vec<Message> {
    let rows = match timeline_rows(conn, session_id) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("消息读取失败: {e}");
            return Vec::new();
        }
    };
    rows.into_iter()
        .map(|row| row.message)
        .collect::<Vec<_>>()
        .into_iter()
        .skip(offset.max(0) as usize)
        .take(limit.max(0) as usize)
        .collect()
}

/// 客户端时间线：应用清空与回退边界，保留压缩边界和原始消息序号。
pub fn timeline_rows(
    conn: &Connection,
    agent_id: &str,
) -> Result<Vec<MessageRow>, rusqlite::Error> {
    let rows = load_messages(conn, agent_id)?;
    let actions = load_actions(conn, agent_id)?;
    Ok(display_message_rows(&rows, &actions))
}

/// UI 历史分页：保留原始消息和压缩/清空/回退/RunEnded 边界。
/// `cursor` 为空时取最新一页；返回的 `next_cursor` 用于继续向前翻旧记录。
pub fn history_page(
    conn: &Connection,
    session_id: &str,
    cursor: Option<&str>,
    limit: usize,
) -> AgentHistoryPage {
    let rows = match load_messages(conn, session_id) {
        Ok(events) => events,
        Err(error) => {
            tracing::warn!("历史读取失败: {error}");
            return AgentHistoryPage::default();
        }
    };
    let actions = match load_actions(conn, session_id) {
        Ok(actions) => actions,
        Err(error) => {
            tracing::warn!("历史操作读取失败: {error}");
            return AgentHistoryPage::default();
        }
    };
    let summaries = rows
        .iter()
        .filter(|row| row.message.kind == MessageKind::Compact)
        .map(|row| (row.seq, row.message.clone()))
        .collect::<std::collections::HashMap<_, _>>();
    let mut entries = Vec::new();
    let first_seq = rows.first().map_or(i64::MAX, |row| row.seq);
    let mut action_idx = 0;
    while action_idx < actions.len() && actions[action_idx].at_seq < first_seq {
        apply_action_to_entries(&mut entries, &actions[action_idx], &summaries);
        action_idx += 1;
    }
    for row in rows {
        if row.message.kind != MessageKind::Environment && row.message.kind != MessageKind::Compact
        {
            entries.push(AgentHistoryEntry::Message {
                seq: row.seq,
                message: row.message,
            });
        }
        while action_idx < actions.len() && actions[action_idx].at_seq == row.seq {
            apply_action_to_entries(&mut entries, &actions[action_idx], &summaries);
            action_idx += 1;
        }
    }
    while action_idx < actions.len() {
        apply_action_to_entries(&mut entries, &actions[action_idx], &summaries);
        action_idx += 1;
    }

    let limit = limit.max(1);
    let end = cursor
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(entries.len())
        .min(entries.len());
    // 分页边界不能切开「工具调用 + 其结果」：翻页交界处若把结果单独带过来，
    // 前插后就是一张没有调用的孤立结果卡。向前让位到调用处（宁可多带几条）
    let mut start = end.saturating_sub(limit);
    while start > 0 && is_tool_result_entry(&entries[start]) {
        start -= 1;
    }
    let page = entries[start..end].to_vec();
    AgentHistoryPage {
        entries: page,
        next_cursor: (start > 0).then(|| start.to_string()),
    }
}

/// 该条目是否是工具结果（分页边界让位用：结果必须跟它的调用同页）
fn is_tool_result_entry(entry: &AgentHistoryEntry) -> bool {
    let AgentHistoryEntry::Message { message, .. } = entry else {
        return false;
    };
    message.kind == MessageKind::ToolResult
}

fn apply_action_to_entries(
    entries: &mut Vec<AgentHistoryEntry>,
    row: &HistoryActionRow,
    summaries: &std::collections::HashMap<i64, Message>,
) {
    match &row.action {
        HistoryAction::Compact {
            summary_seq,
            replaced_through_seq,
        } => {
            if let Some(summary) = summaries.get(summary_seq) {
                // 压缩只影响模型视图：界面历史保留全部原始消息，只在这里打一个标记
                // （用户要能回看压缩之前的完整对话）
                entries.push(AgentHistoryEntry::CompactBoundary {
                    seq: row.seq,
                    summary: summary.clone(),
                    replaced_through_seq: *replaced_through_seq,
                });
            }
        }
        HistoryAction::Clear => {
            entries.clear();
            entries.push(AgentHistoryEntry::Cleared { seq: row.seq });
        }
        HistoryAction::Rewind {
            target_seq, reason, ..
        } => {
            let keep = entries
                .iter()
                .position(|entry| history_entry_seq(entry) == *target_seq)
                .map(|index| index + 1)
                .unwrap_or(0);
            entries.truncate(keep);
            entries.push(AgentHistoryEntry::Rewound {
                seq: row.seq,
                target_seq: *target_seq,
                reason: reason.clone(),
            });
        }
        HistoryAction::RunEnded { run } => {
            entries.push(AgentHistoryEntry::RunEnded {
                seq: row.seq,
                run: run.clone(),
            });
        }
    }
}

fn history_entry_seq(entry: &AgentHistoryEntry) -> i64 {
    match entry {
        AgentHistoryEntry::Message { seq, .. }
        | AgentHistoryEntry::CompactBoundary { seq, .. }
        | AgentHistoryEntry::Cleared { seq }
        | AgentHistoryEntry::Rewound { seq, .. }
        | AgentHistoryEntry::RunEnded { seq, .. } => *seq,
    }
}

/// 回退目标是否仍在当前展示视图里。已被 earlier Rewound 遮蔽的事件不能再作为
/// 新目标，否则会把已经放弃的路径复活。
pub fn rewind_target_visible(conn: &Connection, session_id: &str, target_seq: i64) -> bool {
    let Ok(rows) = load_messages(conn, session_id) else {
        return false;
    };
    let actions = load_actions(conn, session_id).unwrap_or_default();
    display_message_rows(&rows, &actions)
        .iter()
        .any(|row| row.seq == target_seq)
}

/// 列出当前有效历史里的安全回退点。只把用户可理解的边界交给客户端；
/// 排队输入、任务边界与压缩事件仍留在内核轨迹里。
/// 内核内部使用的回退候选：协议读模型加上当前线性存储的边界序号。
#[derive(Clone)]
pub struct RewindCandidate {
    pub point: RewindPoint,
    pub target_seq: i64,
}

pub fn rewind_candidates(conn: &Connection, session_id: &str) -> Vec<RewindCandidate> {
    let Ok(rows) = load_messages(conn, session_id) else {
        return Vec::new();
    };
    let actions = load_actions(conn, session_id).unwrap_or_default();
    let mut out = Vec::new();
    for row in display_message_rows(&rows, &actions) {
        let message = &row.message;
        if !matches!(message.kind, MessageKind::User | MessageKind::Assistant) {
            continue;
        }

        let Some(original_idx) = rows.iter().position(|event| event.seq == row.seq) else {
            continue;
        };
        let prior_actions = actions
            .iter()
            .take_while(|action| action.at_seq < row.seq)
            .cloned()
            .collect::<Vec<_>>();
        let projected = fold_messages(&rows[..=original_idx], &prior_actions);
        if !tool_pairs_complete(&projected) {
            continue;
        }
        let prefix = if message.kind == MessageKind::User {
            "用户"
        } else {
            "助手"
        };
        let preview = message.text_content().unwrap_or("（无文本预览）").trim();
        let target_seq = row.seq;
        let point = RewindPoint {
            id: format!("seq-{target_seq}"),
            kind: if message.kind == MessageKind::User {
                RewindPointKind::UserMessage
            } else {
                RewindPointKind::AssistantMessage
            },
            created_at: row.created_at.clone(),
            label: format!("{prefix}：{}", crate::util::truncate_chars(preview, 80)),
            snapshot_point: None,
            files: Vec::new(),
        };
        out.push(RewindCandidate { point, target_seq });
    }
    out
}

/// 折叠派生消息视图（全会话视角）：按 seq 顺序应用 Message / 压缩边界 /
/// 清空边界 / 对话回退，得到「当前有效」的消息窗口。tool 配对不变量由
/// 写入侧保证（boundary 只落在配对完整边界）。重放产物喂给 ContextManager。
pub fn effective_messages(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<Message>, rusqlite::Error> {
    let rows = load_messages(conn, session_id)?;
    let actions = load_actions(conn, session_id)?;
    Ok(fold_messages(&rows, &actions))
}

/// 截至某序号（含）的折叠派生——rewind 边界校验用（回退后的模型视角先算
/// 一遍，检查工具配对是否完整再落账）
pub fn effective_messages_up_to(
    conn: &Connection,
    session_id: &str,
    up_to_seq: i64,
) -> Result<Vec<Message>, rusqlite::Error> {
    let mut rows = load_messages(conn, session_id)?;
    rows.retain(|row| row.seq <= up_to_seq);
    let actions = load_actions(conn, session_id)?
        .into_iter()
        .filter(|action| action.at_seq <= up_to_seq)
        .collect::<Vec<_>>();
    Ok(fold_messages(&rows, &actions))
}

/// 折叠 Message 列表为「当前有效消息视图」。
fn fold_messages(rows: &[MessageRow], actions: &[HistoryActionRow]) -> Vec<Message> {
    fold_entries(rows, actions)
        .into_iter()
        .map(|(_, message)| message)
        .collect()
}

/// 折叠成有效视图，条目带 seq：压缩要按 seq 判边界，不能靠条数数——
/// 回退（rewind）过的会话里，行还在账本上但已经不在视图里，数条数会把它们算回来。
fn fold_entries(rows: &[MessageRow], actions: &[HistoryActionRow]) -> Vec<(i64, Message)> {
    let summaries = rows
        .iter()
        .filter(|row| row.message.kind == MessageKind::Compact)
        .map(|row| (row.seq, row.message.clone()))
        .collect::<std::collections::HashMap<_, _>>();
    let mut out: Vec<(i64, Message)> = Vec::new();
    let mut action_idx = 0;
    let first_seq = rows.first().map_or(i64::MAX, |row| row.seq);
    while action_idx < actions.len() && actions[action_idx].at_seq < first_seq {
        apply_action_to_view(&mut out, rows, actions, action_idx, &summaries);
        action_idx += 1;
    }
    for row in rows {
        if row.message.kind != MessageKind::Environment && row.message.kind != MessageKind::Compact
        {
            out.push((row.seq, row.message.clone()));
        }
        while action_idx < actions.len() && actions[action_idx].at_seq == row.seq {
            apply_action_to_view(&mut out, rows, actions, action_idx, &summaries);
            action_idx += 1;
        }
    }
    while action_idx < actions.len() {
        apply_action_to_view(&mut out, rows, actions, action_idx, &summaries);
        action_idx += 1;
    }
    out
}

fn apply_action_to_view(
    out: &mut Vec<(i64, Message)>,
    rows: &[MessageRow],
    actions: &[HistoryActionRow],
    action_idx: usize,
    summaries: &std::collections::HashMap<i64, Message>,
) {
    match &actions[action_idx].action {
        HistoryAction::Compact {
            summary_seq,
            replaced_through_seq,
        } => {
            let Some(summary) = summaries.get(summary_seq) else {
                return;
            };
            // 上下文 = 压缩消息 + 边界之后的消息。旧压缩消息的 seq 在日志
            // 尾部、位置却在视图头——按 seq 过滤永远删不掉它（尾部很小被
            // 整段换掉时会复活），取代范围按视图位置解释：旧压缩消息随
            // 下一次压缩一律消隐
            out.retain(|(seq, message)| {
                message.kind != MessageKind::Compact && seq > replaced_through_seq
            });
            out.insert(0, (*summary_seq, summary.clone()));
        }
        HistoryAction::Clear => out.clear(),
        HistoryAction::Rewind { target_seq, .. } => {
            let Some(row_idx) = rows.iter().position(|row| row.seq == *target_seq) else {
                out.clear();
                return;
            };
            let scoped = actions[..action_idx]
                .iter()
                .filter(|action| action.at_seq <= *target_seq)
                .cloned()
                .collect::<Vec<_>>();
            *out = fold_entries(&rows[..=row_idx], &scoped);
        }
        HistoryAction::RunEnded { .. } => {}
    }
}

/// 展示视图：保留原始 Message，但应用清空与回退边界；压缩只影响模型视图。
fn display_message_rows(rows: &[MessageRow], actions: &[HistoryActionRow]) -> Vec<MessageRow> {
    let mut out: Vec<MessageRow> = Vec::new();
    let mut action_idx = 0;
    let first_seq = rows.first().map_or(i64::MAX, |row| row.seq);
    while action_idx < actions.len() && actions[action_idx].at_seq < first_seq {
        apply_action_to_display(&mut out, &actions[action_idx]);
        action_idx += 1;
    }
    for row in rows {
        if row.message.kind != MessageKind::Environment && row.message.kind != MessageKind::Compact
        {
            out.push(row.clone());
        }
        while action_idx < actions.len() && actions[action_idx].at_seq == row.seq {
            apply_action_to_display(&mut out, &actions[action_idx]);
            action_idx += 1;
        }
    }
    while action_idx < actions.len() {
        apply_action_to_display(&mut out, &actions[action_idx]);
        action_idx += 1;
    }
    out
}

fn apply_action_to_display(out: &mut Vec<MessageRow>, action: &HistoryActionRow) {
    match &action.action {
        HistoryAction::Clear => out.clear(),
        HistoryAction::Rewind { target_seq, .. } => {
            out.truncate(
                out.iter()
                    .position(|row| row.seq == *target_seq)
                    .map_or(0, |index| index + 1),
            );
        }
        HistoryAction::Compact { .. } | HistoryAction::RunEnded { .. } => {}
    }
}

/// 工具调用与结果的配对完整性：截断后的消息里每个 ToolUse 都有对应的
/// ToolResult，反之亦然。rewind 边界校验用——拆散配对会导致
/// Anthropic/DeepSeek 端点 400
pub(crate) fn tool_pairs_complete(messages: &[Message]) -> bool {
    use std::collections::HashSet;
    let mut uses: HashSet<&str> = HashSet::new();
    let mut results: HashSet<&str> = HashSet::new();
    for m in messages {
        for b in &m.content {
            match b {
                ContentBlock::ToolUse { id, .. } => {
                    uses.insert(id.as_str());
                }
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    results.insert(tool_use_id.as_str());
                }
                _ => {}
            }
        }
    }
    uses == results
}

/// 是否已物化（索引行存在 = 有历史）
pub fn exists(conn: &Connection, session_id: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
        params![session_id],
        |row| row.get(0),
    )
}

// ─── 列表 / 删除 ────────────────────────────────────────────────

/// 列出会话摘要（按 updated_at DESC；workspace 过滤：None=全部）
pub fn list_session_summaries(
    conn: &Connection,
    workspace: Option<&str>,
) -> Result<Vec<SessionSummary>, rusqlite::Error> {
    let map_row = |row: &rusqlite::Row| -> rusqlite::Result<SessionSummary> {
        let ws: String = row.get(1)?;
        Ok(SessionSummary {
            id: row.get(0)?,
            workspace: if ws.is_empty() { None } else { Some(ws) },
            title: row.get(2)?,
            message_count: row.get::<_, i64>(3)? as u64,
            updated_at: row.get(4)?,
        })
    };
    const SELECT: &str = "SELECT id, workspace, title, message_count, updated_at FROM sessions";
    match workspace {
        Some(w) => {
            let sql = format!("{SELECT} WHERE workspace = ?1 ORDER BY updated_at DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([w], map_row)?;
            rows.collect()
        }
        None => {
            let sql = format!("{SELECT} ORDER BY updated_at DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_row)?;
            rows.collect()
        }
    }
}

// ─── 项目聚合 ────────────────────────────────────────────────────

/// 项目聚合（projects.list）：distinct workspace + 会话数 + 最近活跃，按活跃倒序。
/// 全局会话（workspace 为空串）不参与——项目 = 有归属目录的会话活动。
pub fn list_projects(
    conn: &Connection,
) -> Result<Vec<wem_protocol::project::ProjectSummary>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT workspace, COUNT(*), MAX(updated_at) FROM sessions \
         WHERE workspace != '' GROUP BY workspace ORDER BY MAX(updated_at) DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(wem_protocol::project::ProjectSummary {
            workspace: row.get(0)?,
            session_count: row.get::<_, i64>(1)? as u64,
            last_active: row.get(2)?,
        })
    })?;
    rows.collect()
}

/// 删除会话（事件 + 成员 + 索引行）
pub fn delete_session(conn: &Connection, session_id: &str) -> Result<(), rusqlite::Error> {
    conn.execute(
        "DELETE FROM agent_messages WHERE agent_id = ?1",
        params![session_id],
    )?;
    conn.execute(
        "DELETE FROM agent_history_ops WHERE agent_id = ?1",
        params![session_id],
    )?;
    conn.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
    Ok(())
}

/// 会话销毁的事实面一次删除。文件目录由上层在事务成功后再清理。
pub fn delete_session_facts(
    conn: &Connection,
    session_id: &str,
    agent_ids: &[String],
) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    for agent_id in agent_ids {
        tx.execute("DELETE FROM agent_messages WHERE agent_id = ?1", [agent_id])?;
        tx.execute(
            "DELETE FROM agent_history_ops WHERE agent_id = ?1",
            [agent_id],
        )?;
        tx.execute("DELETE FROM agent_inputs WHERE agent_id = ?1", [agent_id])?;
    }
    tx.execute(
        "DELETE FROM agent_messages
          WHERE agent_id IN (SELECT id FROM agents WHERE origin_session = ?1)",
        [session_id],
    )?;
    tx.execute(
        "DELETE FROM agent_history_ops
          WHERE agent_id IN (SELECT id FROM agents WHERE origin_session = ?1)",
        [session_id],
    )?;
    tx.execute(
        "DELETE FROM agent_inputs
          WHERE agent_id IN (SELECT id FROM agents WHERE origin_session = ?1)",
        [session_id],
    )?;
    tx.execute("DELETE FROM agents WHERE origin_session = ?1", [session_id])?;
    tx.execute(
        "DELETE FROM background_tasks WHERE origin_session = ?1",
        [session_id],
    )?;
    tx.execute("DELETE FROM sessions WHERE id = ?1", [session_id])?;
    tx.commit()
}

pub fn delete_agent_messages(conn: &Connection, agent_id: &str) -> Result<(), rusqlite::Error> {
    conn.execute(
        "DELETE FROM agent_messages WHERE agent_id = ?1",
        params![agent_id],
    )?;
    conn.execute(
        "DELETE FROM agent_history_ops WHERE agent_id = ?1",
        params![agent_id],
    )?;
    Ok(())
}

pub fn delete_agent_inputs(conn: &Connection, agent_id: &str) -> Result<(), rusqlite::Error> {
    conn.execute("DELETE FROM agent_inputs WHERE agent_id = ?1", [agent_id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::message::MessageSender;
    use wem_protocol::session::AgentConfig;

    fn empty_notice() -> Message {
        Message::from_parts(
            MessageSender::new(MessageSender::SYSTEM),
            MessageKind::Notice,
            Vec::new(),
        )
    }

    fn search_timeline(
        conn: &Connection,
        agent_id: &str,
        query: &str,
        limit: usize,
    ) -> Vec<Message> {
        timeline_rows(conn, agent_id)
            .unwrap()
            .into_iter()
            .filter(|row| {
                row.message
                    .text_content()
                    .is_some_and(|text| text.contains(query))
            })
            .take(limit)
            .map(|row| row.message)
            .collect()
    }

    /// 清空边界：恢复会话时只重放清空之后的消息（/clear 的持久一半）。
    /// 只清内存不落边界，会让「界面空了、恢复后又全回来」
    #[test]
    fn cleared_boundary_resets_replay() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        append(&conn, "s1", Some("s1"), &Message::user("清空前的话"), "t").unwrap();
        write_history(&conn, "s1", Some("s1"), &HistoryWrite::Clear, "t").unwrap();
        append(&conn, "s1", Some("s1"), &Message::user("清空后的话"), "t").unwrap();

        let derived = effective_messages(&conn, "s1").unwrap();
        assert_eq!(derived.len(), 1, "只该剩清空之后那条: {derived:?}");
        assert_eq!(
            derived[0].text_content(),
            Some("清空后的话"),
            "清空边界之前的消息不能重放回来"
        );

        let shown = display_messages(&conn, "s1", 0, 100);
        assert_eq!(shown.len(), 1, "展示和搜索同样以清空后的对话为准");
        assert!(search_timeline(&conn, "s1", "清空前", 10).is_empty());
    }

    /// 压缩边界晚于快照期间新增消息写入时，base_len 之后的条目重放必须保留。
    /// 只保存摘要和尾部会把边界之前的后加消息一起清掉，恢复后静默丢历史。
    #[test]
    fn compact_replay_keeps_messages_added_after_snapshot() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let snapshot: Vec<Message> = (0..6).map(|i| Message::user(format!("m{i}"))).collect();
        for message in &snapshot {
            append(&conn, "s1", Some("s1"), message, "t").unwrap();
        }
        append(&conn, "s1", Some("s1"), &Message::user("after-1"), "t").unwrap();
        append(&conn, "s1", Some("s1"), &Message::user("after-2"), "t").unwrap();
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: Message::user("summary"),
                // 取代前 4 条（m0..m3），保留尾部 m4、m5
                replaced_messages: snapshot.len() - 2,
            },
            "t",
        )
        .unwrap();

        let derived = effective_messages(&conn, "s1").unwrap();
        let texts: Vec<&str> = derived.iter().filter_map(Message::text_content).collect();
        assert_eq!(texts, ["summary", "m4", "m5", "after-1", "after-2"]);
    }

    /// 压缩边界按 seq 判定：回退过的行还留在账本上，数条数会把它们重新数回视图。
    #[test]
    fn compact_replay_uses_seq_boundary_not_row_count() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for i in 0..6 {
            append(
                &conn,
                "s1",
                Some("s1"),
                &Message::user(format!("m{i}")),
                "t",
            )
            .unwrap();
        }
        // 回退到 m2：m3..m5 留在账本上，但已经不在视图里
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Rewind {
                target_seq: 2,
                snapshot_point: None,
                reason: "test".into(),
                notice: Message::user("rewound"),
            },
            "t",
        )
        .unwrap();

        let view_len = effective_messages(&conn, "s1").unwrap().len();
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: Message::user("summary"),
                // 只取代回退后视图的第一条，边界落在 seq 0
                replaced_messages: 1,
            },
            "t",
        )
        .unwrap();

        let derived = effective_messages(&conn, "s1").unwrap();
        let texts: Vec<&str> = derived.iter().filter_map(Message::text_content).collect();
        assert_eq!(
            texts.len(),
            view_len,
            "压缩只该换成一条摘要，不应把回退掉的行数回来: {texts:?}"
        );
        assert_eq!(texts[0], "summary");
        assert!(
            !texts
                .iter()
                .any(|text| text == &"m3" || text == &"m4" || text == &"m5"),
            "回退掉的消息不能出现在压缩后的视图里: {texts:?}"
        );
    }

    /// 压缩只影响模型视图：界面历史保留压缩之前的全部消息，只留一个边界标记。
    #[test]
    fn history_page_keeps_messages_before_compact_boundary() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for i in 0..6 {
            append(
                &conn,
                "s1",
                Some("s1"),
                &Message::user(format!("m{i}")),
                "t",
            )
            .unwrap();
        }
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: Message::user("summary"),
                replaced_messages: 4,
            },
            "t",
        )
        .unwrap();

        let page = history_page(&conn, "s1", None, 100);
        let texts: Vec<&str> = page
            .entries
            .iter()
            .filter_map(|entry| match entry {
                wem_protocol::session::AgentHistoryEntry::Message { message, .. } => {
                    message.text_content()
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            ["m0", "m1", "m2", "m3", "m4", "m5"],
            "压缩不能从界面历史里删消息: {texts:?}"
        );
        assert!(
            page.entries.iter().any(|entry| matches!(
                entry,
                wem_protocol::session::AgentHistoryEntry::CompactBoundary { .. }
            )),
            "压缩处要留一个边界标记"
        );
    }

    /// 连续两次压缩：第二次的「被取代条数」从视图头数起（视图头是上一版
    /// 压缩消息，不是磁盘行 0）。按磁盘行号换算边界会把已压缩的内容在
    /// 重放时复活回来
    #[test]
    fn second_compaction_boundary_follows_the_view_head() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for i in 0..6 {
            append(
                &conn,
                "s1",
                Some("s1"),
                &Message::user(format!("m{i}")),
                "t",
            )
            .unwrap();
        }
        // 第一次：取代前 4 条（m0..m3），视图变 [S1, m4, m5]
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: Message::user("S1"),
                replaced_messages: 4,
            },
            "t",
        )
        .unwrap();
        // 第二次：取代视图前 2 条（S1 + m4），边界必须落在 m4 的 seq 上
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: Message::user("S2"),
                replaced_messages: 2,
            },
            "t",
        )
        .unwrap();

        let texts: Vec<String> = effective_messages(&conn, "s1")
            .unwrap()
            .iter()
            .filter_map(|message| message.text_content().map(str::to_string))
            .collect();
        assert_eq!(
            texts,
            ["S2".to_string(), "m5".to_string()],
            "第二次压缩后只剩新摘要与未参与压缩的尾部: {texts:?}"
        );
    }

    /// replaced_messages = 0 的语义是「只写摘要、不取代任何东西」：重放时
    /// 原始消息全保留
    #[test]
    fn compact_with_zero_replaced_only_prepends_summary() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for i in 0..3 {
            append(
                &conn,
                "s1",
                Some("s1"),
                &Message::user(format!("m{i}")),
                "t",
            )
            .unwrap();
        }
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: Message::user("summary"),
                replaced_messages: 0,
            },
            "t",
        )
        .unwrap();

        let texts: Vec<String> = effective_messages(&conn, "s1")
            .unwrap()
            .iter()
            .filter_map(|message| message.text_content().map(str::to_string))
            .collect();
        assert_eq!(
            texts,
            [
                "summary".to_string(),
                "m0".to_string(),
                "m1".to_string(),
                "m2".to_string()
            ]
        );
    }

    #[test]
    fn message_time_filter_uses_persisted_millis() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let mut first = Message::user("first");
        first.created_at_ms = 1_000;
        let mut second = Message::user("second");
        second.created_at_ms = 2_000;
        append(&conn, "s1", Some("s1"), &first, "t1").unwrap();
        append(&conn, "s1", Some("s1"), &second, "t2").unwrap();

        let found = messages_between(&conn, "s1", 1_500, 2_500).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].text_content(), Some("second"));
    }

    /// 排队输入对账：queued 未销账按序返回、claimed 销账后清空——
    /// 崩溃恢复重投的依据（02 末节）
    #[test]
    fn pending_queued_inputs_reconciles() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let queued = |id: &str, text: &str| InputCommand::Enqueue {
            id: id.into(),
            delivery: wem_protocol::session::DeliveryMode::FollowUp,
            message: Message::user(text),
        };
        write_input(&conn, "s1", &queued("q1", "hello"), "t").unwrap();
        write_input(&conn, "s1", &queued("q2", "world"), "t").unwrap();
        assert!(
            load_messages(&conn, "s1").unwrap().is_empty(),
            "待处理输入属于输入账本，不属于消息历史"
        );

        let pending = pending_queued_inputs(&conn, "s1");
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].0, "q1", "按入队序");
        assert_eq!(pending[0].1.text_content(), Some("hello"));

        // q1 被消费（销账）→ 只剩 q2
        write_input(
            &conn,
            "s1",
            &InputCommand::Claim {
                ids: vec!["q1".into()],
            },
            "t",
        )
        .unwrap();
        let pending = pending_queued_inputs(&conn, "s1");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, "q2");
        assert!(load_messages(&conn, "s1").unwrap().is_empty());
    }

    /// 原子转正：第二次 claim 不再返回同一批输入，消息表也只写一份。
    #[test]
    fn claim_pending_inputs_is_idempotent_across_crashes() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for (id, text) in [("q1", "hello"), ("q2", "world")] {
            write_input(
                &conn,
                "s1",
                &InputCommand::Enqueue {
                    id: id.into(),
                    delivery: wem_protocol::session::DeliveryMode::FollowUp,
                    message: Message::user(text),
                },
                "t",
            )
            .unwrap();
        }

        let first = claim_pending_queued_inputs(&conn, "s1", "s1", "t2").unwrap();
        let second = claim_pending_queued_inputs(&conn, "s1", "s1", "t3").unwrap();
        assert_eq!(first.len(), 2);
        assert!(second.is_empty());
        assert_eq!(effective_messages(&conn, "s1").unwrap().len(), 2);
        assert!(pending_queued_inputs(&conn, "s1").is_empty());
    }

    /// 物化从 Agent 当前配置读取 workspace。
    #[test]
    fn materialize_reads_workspace_and_config_from_agent_state() {
        let db = crate::repo::init_memory_db();
        let cfg = AgentConfig {
            model: "m1".into(),
            working_dir: "L:\\proj".into(),
            ..Default::default()
        };
        crate::repo::agent_repo::insert_main(&db, "room-1", "room-1", &cfg).unwrap();
        let conn = crate::repo::init::lock_db(&db);
        materialize(&conn, "room-1", "room-1", "t1").unwrap();
        let ws: String = conn
            .query_row(
                "SELECT workspace FROM sessions WHERE id = ?1",
                params!["room-1"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ws, "L:\\proj", "物化的 workspace 来自 Agent 当前配置");

        let cfg2 = crate::repo::agent_repo::get_config_conn(&conn, "room-1").unwrap();
        assert_eq!(cfg2.model, "m1");
    }

    /// 对话回退：物理行全保留、有效视图截断到目标边界、回退后还能继续追加。
    /// 这是 rewind 的核心不变量——不删旧事件，只改变派生视图
    #[test]
    fn rewind_truncates_effective_history_and_keeps_physical_rows() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let seq_a = append(&conn, "s1", Some("s1"), &Message::user("A"), "t").unwrap();
        let seq_b = append(&conn, "s1", Some("s1"), &Message::user("B"), "t").unwrap();
        let seq_c = append(&conn, "s1", Some("s1"), &Message::user("C"), "t").unwrap();
        // 回退到 B（含），把 C 回退掉
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Rewind {
                target_seq: seq_b,
                snapshot_point: None,
                reason: "undo".into(),
                notice: empty_notice(),
            },
            "t",
        )
        .unwrap();
        // 回退后继续追加：D 应该接在 B 之后
        let seq_d = append(&conn, "s1", Some("s1"), &Message::user("D"), "t").unwrap();

        // 有效视图 = A, B, D（C 被回退掉，D 续上）
        let derived = effective_messages(&conn, "s1").unwrap();
        let texts: Vec<&str> = derived.iter().filter_map(|m| m.text_content()).collect();
        assert_eq!(
            texts,
            vec!["A", "B", "D"],
            "回退后有效视图不对: {derived:?}"
        );

        // 物理行全保留：5 条都在（A/B/C/Rewound/D）
        let events = load_messages(&conn, "s1").unwrap();
        assert_eq!(events.len(), 5, "旧事件不得物理删除");
        assert!(events.iter().any(|e| e.seq == seq_a));
        assert!(events.iter().any(|e| e.seq == seq_b));
        assert!(events.iter().any(|e| e.seq == seq_c), "被回退的 C 仍在盘上");

        // 展示视图也截断（不展示被回退掉的 C）
        let shown = display_messages(&conn, "s1", 0, 100);
        let shown_texts: Vec<&str> = shown.iter().filter_map(|m| m.text_content()).collect();
        assert_eq!(
            shown_texts,
            vec!["A", "B", "D"],
            "展示视图也要截断: {shown:?}"
        );

        // 搜索与回退目标都基于当前有效视图：C 物理存在，但不能被找回或复活
        assert!(search_timeline(&conn, "s1", "C", 10).is_empty());
        assert_eq!(search_timeline(&conn, "s1", "D", 10).len(), 1);
        assert!(!rewind_target_visible(&conn, "s1", seq_c));
        assert!(rewind_target_visible(&conn, "s1", seq_b));

        let points = rewind_candidates(&conn, "s1");
        let targets: Vec<i64> = points.iter().map(|point| point.target_seq).collect();
        assert_eq!(
            targets,
            vec![seq_a, seq_b, seq_d],
            "回退点只来自当前有效视图，最后一条完整消息也可选"
        );
        assert!(
            points
                .iter()
                .all(|point| point.point.id == format!("seq-{}", point.target_seq))
        );
    }

    /// 回退边界不能拆散 tool_use ↔ tool_result 配对；完整的才放行
    #[test]
    fn rewind_boundary_respects_tool_pairs() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);

        // 一轮完整工具交互：assistant tool_use + tool_result
        let use_msg = Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "file_read".into(),
                input: serde_json::json!({}),
            }],
        );
        let result_msg = Message::from_parts(
            MessageSender::new(MessageSender::TOOL),
            MessageKind::ToolResult,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: vec![ContentBlock::Text { text: "ok".into() }],
                is_error: false,
                artifact: None,
            }],
        );
        append(&conn, "s1", Some("s1"), &Message::user("hi"), "t").unwrap();
        let seq_use = append(&conn, "s1", Some("s1"), &use_msg, "t").unwrap();
        let seq_result = append(&conn, "s1", Some("s1"), &result_msg, "t").unwrap();

        // 截到 tool_use 之后、tool_result 之前 → 孤儿 tool_use，不完整
        let mid = effective_messages_up_to(&conn, "s1", seq_use).unwrap();
        assert!(!tool_pairs_complete(&mid), "截在配对中间应判不完整");
        // 截到 tool_result 之后 → 完整
        let whole = effective_messages_up_to(&conn, "s1", seq_result).unwrap();
        assert!(tool_pairs_complete(&whole), "整轮工具交互应判完整");

        let points = rewind_candidates(&conn, "s1");
        assert!(
            points.iter().all(|point| point.target_seq != seq_use),
            "不能提供拆散工具配对的回退点"
        );
    }

    /// 多条 rewind 事件按 seq 顺序依次折叠，后一条以「当时」的投影为基准
    #[test]
    fn rewind_stacks_in_order() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let seq_a = append(&conn, "s1", Some("s1"), &Message::user("A"), "t").unwrap();
        let seq_b = append(&conn, "s1", Some("s1"), &Message::user("B"), "t").unwrap();
        let seq_c = append(&conn, "s1", Some("s1"), &Message::user("C"), "t").unwrap();
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Rewind {
                target_seq: seq_b,
                snapshot_point: None,
                reason: "undo".into(),
                notice: empty_notice(),
            },
            "t",
        )
        .unwrap();
        append(&conn, "s1", Some("s1"), &Message::user("D"), "t").unwrap();
        // 再回退到 A：A/B/C/D 全被截掉，只剩 A
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Rewind {
                target_seq: seq_a,
                snapshot_point: None,
                reason: "further".into(),
                notice: empty_notice(),
            },
            "t",
        )
        .unwrap();

        let derived = effective_messages(&conn, "s1").unwrap();
        let texts: Vec<&str> = derived.iter().filter_map(|m| m.text_content()).collect();
        assert_eq!(texts, vec!["A"], "多条回退按序折叠: {derived:?}");
        assert!(seq_c > seq_b, "测试前提：seq 单调递增");
    }
}
