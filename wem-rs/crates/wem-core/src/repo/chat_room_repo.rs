//! ChatRoom 数据访问层
//!
//! 事件流（chat_room_events）是唯一真相：本模块负责事件的追加、
//! 消息视图的折叠派生、索引行（chat_rooms）维护与崩溃修复。
//! 老的 agent_sessions/agent_messages 全量重写模式已随 ChatRoom 模型退役。

use rusqlite::{params, Connection};

use wem_protocol::message::{ContentBlock, Message};
use wem_protocol::chat_room::{AgentConfig, ChatRoomSummary, ParticipantKind};

use crate::agent::chat_room::events::{ChatRoomEvent, TurnEndReason};
use crate::repo::Db;

/// 事件行（读出形态；data 已解析为 ChatRoomEvent）
pub struct EventRow {
    pub seq: i64,
    pub actor: Option<String>,
    pub audience: Option<String>,
    pub event: ChatRoomEvent,
}

// ─── 物化（首条用户消息时落盘）─────────────────────────────────

/// 物化时的成员描述（config 属于事件流真相，走 agent_joined 事件持久化）
pub struct ParticipantRow {
    pub actor_id: String,
    pub kind: ParticipantKind,
    /// sub 成员的所属主 agent
    pub parent_actor: Option<String>,
    /// agent 成员的能力配置（resume 恢复执行能力用；user 为 None）
    pub config: Option<AgentConfig>,
}

/// 物化聊天室：写索引行 + 成员表 + meta/agent_joined 初始事件。
/// 此前 create 只存在于内存（空房零残留）；本函数是唯一的落盘入口。
pub fn materialize(
    conn: &Connection,
    chat_room_id: &str,
    workspace: Option<&str>,
    participants: &[ParticipantRow],
    now: &str,
) -> Result<i64, rusqlite::Error> {
    conn.execute(
        "INSERT INTO chat_rooms (id, workspace, title, message_count, created_at, updated_at)
         VALUES (?1, ?2, '', 0, ?3, ?3)",
        params![chat_room_id, workspace.unwrap_or(""), now],
    )?;
    for p in participants {
        conn.execute(
            "INSERT INTO chat_room_participants (chat_room_id, actor_id, kind, parent_actor, joined_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![chat_room_id, p.actor_id, p.kind.as_str(), p.parent_actor, now],
        )?;
    }
    let mut last_seq = append(
        conn,
        chat_room_id,
        Some("system"),
        None,
        &ChatRoomEvent::Meta { workspace: workspace.map(String::from) },
        now,
    )?;
    // agent 成员的加入事件（带能力配置——resume 从这里恢复执行能力）
    for p in participants {
        if p.kind != ParticipantKind::User {
            last_seq = append(
                conn,
                chat_room_id,
                Some(&p.actor_id),
                None,
                &ChatRoomEvent::AgentJoined {
                    kind: p.kind,
                    parent_actor: p.parent_actor.clone(),
                    config: p.config.clone(),
                },
                now,
            )?;
        }
    }
    Ok(last_seq)
}

// ─── 事件追加（唯一写入路径）───────────────────────────────────

/// 追加单条事件（seq 取房内 MAX+1），message 事件同步维护索引行计数与 updated_at
pub fn append(
    conn: &Connection,
    chat_room_id: &str,
    actor: Option<&str>,
    audience: Option<&str>,
    event: &ChatRoomEvent,
    now: &str,
) -> Result<i64, rusqlite::Error> {
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), -1) + 1 FROM chat_room_events WHERE chat_room_id = ?1",
        params![chat_room_id],
        |row| row.get(0),
    )?;
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
    conn.execute(
        "INSERT INTO chat_room_events (chat_room_id, seq, type, actor, audience, data, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![chat_room_id, seq, event.type_name(), actor, audience, data, now],
    )?;
    // message 事件维护索引行（计数 + 时间戳；首条 user 消息派生 title）
    if let ChatRoomEvent::Message { message } = event {
        let title = first_text(message);
        conn.execute(
            "UPDATE chat_rooms SET message_count = message_count + 1, updated_at = ?2,
                title = CASE WHEN title = '' AND ?3 != '' THEN ?3 ELSE title END
             WHERE id = ?1",
            params![chat_room_id, now, title],
        )?;
    } else {
        conn.execute(
            "UPDATE chat_rooms SET updated_at = ?2 WHERE id = ?1",
            params![chat_room_id, now],
        )?;
    }
    Ok(seq)
}

/// 消息首块文本（title 派生：首条 user 消息截 80 字符）
fn first_text(msg: &Message) -> String {
    for block in &msg.content {
        if let ContentBlock::Text { text } = block {
            let t = text.trim().replace('\n', " ");
            if !t.is_empty() {
                return truncate_chars(&t, 80);
            }
        }
    }
    String::new()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

// ─── 读取与派生 ──────────────────────────────────────────────────

/// 读全部事件（按 seq 升序；坏行容错跳过）
pub fn load_events(conn: &Connection, chat_room_id: &str) -> Result<Vec<EventRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT seq, actor, audience, data FROM chat_room_events
         WHERE chat_room_id = ?1 ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![chat_room_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (seq, actor, audience, data) = r?;
        // 未知事件类型跳过（前向兼容：新版本写入的事件旧版本读取不炸）。
        // 反序列化失败要告警——静默跳过会留下孤儿 tool_use（协议 400）且无从排查
        match serde_json::from_str::<ChatRoomEvent>(&data) {
            Ok(event) => out.push(EventRow { seq, actor, audience, event }),
            Err(e) => tracing::warn!(seq, error = %e, "chat_room 事件反序列化失败，已跳过（schema 变更前的旧数据或损坏行）"),
        }
    }
    Ok(out)
}

/// 折叠派生消息视图（全房间视角）：
/// 取最新 compact_boundary，其摘要作为头部，之前的消息全部跳过，
/// 之后的消息原样输出。tool 配对不变量由写入侧保证（boundary 只落在配对完整边界）。
pub fn derive_messages(conn: &Connection, chat_room_id: &str) -> Result<Vec<Message>, rusqlite::Error> {
    let events = load_events(conn, chat_room_id)?;
    let boundary = events.iter().rposition(|r| {
        matches!(&r.event, ChatRoomEvent::CompactBoundary { .. })
    });
    let mut out = Vec::new();
    match boundary {
        Some(idx) => {
            if let ChatRoomEvent::CompactBoundary { summary, .. } = &events[idx].event {
                out.push(summary.clone());
            }
            for r in &events[idx + 1..] {
                if let ChatRoomEvent::Message { message } = &r.event {
                    out.push(message.clone());
                }
            }
        }
        None => {
            for r in &events {
                if let ChatRoomEvent::Message { message } = &r.event {
                    out.push(message.clone());
                }
            }
        }
    }
    Ok(out)
}

/// 是否已物化（索引行存在 = 有历史）
pub fn exists(conn: &Connection, chat_room_id: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_rooms WHERE id = ?1)",
        params![chat_room_id],
        |row| row.get(0),
    )
}

// ─── 列表 / 删除 ────────────────────────────────────────────────

/// 列出房间摘要（按 updated_at DESC；workspace 过滤：None=全部）
pub fn list_chat_room_summaries(
    conn: &Connection,
    workspace: Option<&str>,
) -> Result<Vec<ChatRoomSummary>, rusqlite::Error> {
    let map_row = |row: &rusqlite::Row| -> rusqlite::Result<ChatRoomSummary> {
        let ws: String = row.get(1)?;
        Ok(ChatRoomSummary {
            id: row.get(0)?,
            workspace: if ws.is_empty() { None } else { Some(ws) },
            title: row.get(2)?,
            message_count: row.get::<_, i64>(3)? as u64,
            updated_at: row.get(4)?,
        })
    };
    const SELECT: &str =
        "SELECT id, workspace, title, message_count, updated_at FROM chat_rooms";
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

/// 项目聚合（projects.list）：distinct workspace + 房间数 + 最近活跃，按活跃倒序。
/// 全局房间（workspace 为空串）不参与——项目 = 有归属目录的会话活动。
pub fn list_projects(conn: &Connection) -> Result<Vec<wem_protocol::project::ProjectSummary>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT workspace, COUNT(*), MAX(updated_at) FROM chat_rooms \
         WHERE workspace != '' GROUP BY workspace ORDER BY MAX(updated_at) DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(wem_protocol::project::ProjectSummary {
            workspace: row.get(0)?,
            room_count: row.get::<_, i64>(1)? as u64,
            last_active: row.get(2)?,
        })
    })?;
    rows.collect()
}

/// 删除房间（事件 + 成员 + 索引行）
pub fn delete_chat_room(conn: &Connection, chat_room_id: &str) -> Result<(), rusqlite::Error> {
    conn.execute("DELETE FROM chat_room_events WHERE chat_room_id = ?1", params![chat_room_id])?;
    conn.execute("DELETE FROM chat_room_participants WHERE chat_room_id = ?1", params![chat_room_id])?;
    conn.execute("DELETE FROM chat_rooms WHERE id = ?1", params![chat_room_id])?;
    Ok(())
}

// ─── 崩溃修复 ────────────────────────────────────────────────────

/// 启动时修复：房间内有 turn_start 无配对 turn_end → 追加合成 turn_end(interrupted)。
/// 保证事件流语义闭合（每轮 turn 有始有终）。
pub fn repair_unclosed_turns(db: &Db) {
    let conn = crate::repo::init::lock_db(db);
    let orphan: Vec<String> = match conn.prepare(
        "SELECT DISTINCT e.chat_room_id FROM chat_room_events e
         WHERE e.type = 'turn_start'
           AND NOT EXISTS (
             SELECT 1 FROM chat_room_events t
             WHERE t.chat_room_id = e.chat_room_id AND t.seq > e.seq AND t.type = 'turn_end'
           )",
    ) {
        Ok(mut stmt) => stmt
            .query_map([], |row| row.get(0))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default(),
        Err(_) => return,
    };
    for chat_room_id in orphan {
        let now = crate::util::now_iso();
        let _ = append(
            &conn,
            &chat_room_id,
            Some("system"),
            None,
            &ChatRoomEvent::TurnEnd { reason: TurnEndReason::Interrupted },
            &now,
        );
        tracing::warn!("房间 {chat_room_id} 有未闭合 turn，已合成 interrupted 收尾");
    }
}
