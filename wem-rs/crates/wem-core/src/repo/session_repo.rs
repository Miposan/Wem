//! Session 数据访问层
//!
//! 事件流（session_events）是唯一真相：本模块负责事件的追加、
//! 消息视图的折叠派生、索引行（sessions）维护与崩溃修复。
//! 老的 agent_sessions/agent_messages 全量重写模式已随 Session 模型退役。

use rusqlite::{params, Connection};

use wem_protocol::context::ViewedMessage;
use wem_protocol::message::{ContentBlock, Message};
use wem_protocol::session::{AgentConfig, MessageSource, SessionSummary};

use crate::agent::sessions::events::{SessionEvent, LoopEndReason};
use crate::repo::Db;

/// 事件行（读出形态；data 已解析为 SessionEvent）
pub struct EventRow {
    pub seq: i64,
    pub actor: Option<String>,
    pub event: SessionEvent,
}

// ─── 物化（首条用户消息时落盘）─────────────────────────────────

/// 物化会话：建 sessions 索引行（会话列表从此可见）。
/// 配置不在这里写——出生 Meta 在建会话时已入流，这里从流里读最后一条
/// Meta 拿 workspace 与配置（含出生后、首条消息前的修改）。
/// 此前 create 只存在于内存；流里有 Meta 但没聊过的会话不进列表（列表
/// 读索引行），惰性语义不变
pub fn materialize(
    conn: &Connection,
    session_id: &str,
    now: &str,
) -> Result<(), rusqlite::Error> {
    let (workspace, _config) = match last_meta(conn, session_id) {
        Some((ws, cfg)) => (ws, cfg),
        None => (None, AgentConfig::default()), // 旧版数据无 Meta：按默认建行，恢复再兜底
    };
    conn.execute(
        "INSERT INTO sessions (id, workspace, title, message_count, created_at, updated_at)
         VALUES (?1, ?2, '', 0, ?3, ?3)",
        params![session_id, workspace.as_deref().unwrap_or(""), now],
    )?;
    Ok(())
}

/// 读流里最后一条 Meta（workspace + 主 agent 配置）。
/// 配置的持久真相在流的 Meta 事件里：出生写第一条、改配置追加，
/// 恢复 / 唤醒 / 物化都取最后一个——主会话与子 agent 同一套机制
pub fn last_meta(conn: &Connection, session_id: &str) -> Option<(Option<String>, AgentConfig)> {
    conn.query_row(
        "SELECT data FROM session_events WHERE session_id = ?1 AND type = ?2 ORDER BY seq DESC LIMIT 1",
        params![session_id, SessionEvent::META_TYPE_NAME],
        |row| row.get::<_, String>("data"),
    )
    .ok()
    .and_then(|data| {
        serde_json::from_str::<SessionEvent>(&data).ok().and_then(|e| match e {
            SessionEvent::Meta { workspace, main_agent } => Some((workspace, main_agent)),
            _ => None,
        })
    })
}

// ─── 事件追加（唯一写入路径）───────────────────────────────────

/// 追加单条事件（seq 取房内 MAX+1），message 事件同步维护索引行计数与 updated_at
pub fn append(
    conn: &Connection,
    session_id: &str,
    actor: Option<&str>,
    event: &SessionEvent,
    now: &str,
) -> Result<i64, rusqlite::Error> {
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
    // seq 由 INSERT..SELECT 一条语句取（MAX(seq)+1 走 (session_id, seq) 索引）：
    // 原来查一次再插一次是两次往返，而每个 step 会有好几条事件
    let seq: i64 = conn.query_row(
        "INSERT INTO session_events (session_id, seq, type, actor, data, created_at)
         SELECT ?1, COALESCE(MAX(seq), -1) + 1, ?2, ?3, ?4, ?5
           FROM session_events WHERE session_id = ?1
         RETURNING seq",
        params![session_id, event.type_name(), actor, data, now],
        |row| row.get(0),
    )?;
    // message 事件维护索引行（计数 + 时间戳；首条 user 消息派生 title）
    if let SessionEvent::Message { message, .. } = event {
        let title = first_text(message);
        conn.execute(
            "UPDATE sessions SET message_count = message_count + 1, updated_at = ?2,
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
    Ok(seq)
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

/// 读全部事件（按 seq 升序；坏行容错跳过）
pub fn load_events(conn: &Connection, session_id: &str) -> Result<Vec<EventRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT seq, actor, data FROM session_events
         WHERE session_id = ?1 ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![session_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (seq, actor, data) = r?;
        // 未知事件类型跳过（前向兼容：新版本写入的事件旧版本读取不炸）。
        // 反序列化失败要告警——静默跳过会留下孤儿 tool_use（协议 400）且无从排查
        match serde_json::from_str::<SessionEvent>(&data) {
            Ok(event) => out.push(EventRow { seq, actor, event }),
            Err(e) => tracing::warn!(seq, error = %e, "session 事件反序列化失败，已跳过（schema 变更前的旧数据或损坏行）"),
        }
    }
    Ok(out)
}

/// 读事件流尾部 N 条（agent_log 用；seq 降序取再翻回升序）。
/// 子 agent 的流也用本函数——session_id 传 agent_id
pub fn tail_events(conn: &Connection, session_id: &str, n: usize) -> Vec<SessionEvent> {
    let mut stmt = match conn.prepare(
        "SELECT data FROM session_events WHERE session_id = ?1 ORDER BY seq DESC LIMIT ?2",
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
                .map_err(|e| tracing::warn!("事件反序列化失败: {e}"))
                .ok()
        })
        .collect()
}

/// 流是否存在（有任意事件行）——索引行缺失但流在的孤儿会话恢复用
/// （创建后从未发消息的会话：只有流里的 Meta 行，没有 sessions 索引行）
pub fn has_events(conn: &Connection, session_id: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_events WHERE session_id = ?1)",
        [session_id],
        |row| row.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

/// 未消费的排队输入（崩溃恢复重投用）：按 seq 重放 input_queued / input_claimed
/// 对账，未销账的条目按入队序返回。它们从未被处理过——重投为普通用户消息是安全的
pub fn pending_queued_inputs(conn: &Connection, session_id: &str) -> Vec<(String, Message)> {
    let mut stmt = match conn.prepare(
        "SELECT data FROM session_events WHERE session_id = ?1 AND type IN ('input_queued', 'input_claimed') ORDER BY seq",
    ) {
        Ok(s) => s,
        Err(e) => { tracing::warn!("排队输入读取失败: {e}"); return Vec::new(); }
    };
    let rows = stmt.query_map(params![session_id], |row| row.get::<_, String>(0));
    let datas = match rows {
        Ok(r) => r.flatten().collect::<Vec<_>>(),
        Err(e) => { tracing::warn!("排队输入读取失败: {e}"); return Vec::new(); }
    };
    let mut pending: Vec<(String, Message)> = Vec::new();
    for d in datas {
        match serde_json::from_str::<SessionEvent>(&d) {
            Ok(SessionEvent::InputQueued { id, message, .. }) => pending.push((id, message)),
            Ok(SessionEvent::InputClaimed { ids }) => {
                pending.retain(|(id, _)| !ids.contains(id));
            }
            _ => {}
        }
    }
    pending
}

/// 读消息事件（展示用：只取 Message 事件，按 seq 升序分页）。offset 从 0 起。
/// 不做折叠——展示要的是原始历史，不是发给模型的视图
pub fn messages(conn: &Connection, session_id: &str, offset: i64, limit: i64) -> Vec<Message> {
    let mut stmt = match conn.prepare(
        "SELECT data FROM session_events WHERE session_id = ?1 AND type = ?2 ORDER BY seq LIMIT ?3 OFFSET ?4",
    ) {
        Ok(s) => s,
        Err(e) => { tracing::warn!("消息读取失败: {e}"); return Vec::new(); }
    };
    let rows = stmt.query_map(
        params![session_id, SessionEvent::MESSAGE_TYPE_NAME, limit, offset],
        |row| row.get::<_, String>(0),
    );
    let datas = match rows {
        Ok(r) => r.flatten().collect::<Vec<_>>(),
        Err(e) => { tracing::warn!("消息读取失败: {e}"); return Vec::new(); }
    };
    datas.into_iter().filter_map(|d| {
        serde_json::from_str::<SessionEvent>(&d).ok().and_then(|e| match e {
            SessionEvent::Message { message, .. } => Some(message),
            _ => None,
        })
    }).collect()
}

/// 检索消息（关键词模糊匹配消息文本，按 seq 升序，最多 limit 条）。
/// SQL 只取 message 事件，文本匹配在 Rust 侧做——data 列是 JSON，SQL 的
/// LIKE 会误匹配字段名，精筛必须落在文本内容上。单会话量级够用；
/// 将来要跨会话全局检索再上 FTS
pub fn search_messages(conn: &Connection, session_id: &str, query: &str, limit: i64) -> Vec<Message> {
    let mut stmt = match conn.prepare(
        "SELECT data FROM session_events WHERE session_id = ?1 AND type = ?2 ORDER BY seq",
    ) {
        Ok(s) => s,
        Err(e) => { tracing::warn!("消息检索失败: {e}"); return Vec::new(); }
    };
    let rows = stmt.query_map(params![session_id, SessionEvent::MESSAGE_TYPE_NAME], |row| row.get::<_, String>(0));
    let datas = match rows {
        Ok(r) => r.flatten().collect::<Vec<_>>(),
        Err(e) => { tracing::warn!("消息检索失败: {e}"); return Vec::new(); }
    };
    let mut out = Vec::new();
    for d in datas {
        if let Ok(SessionEvent::Message { message, .. }) = serde_json::from_str::<SessionEvent>(&d)
            && message.text_content().map(|t| t.contains(query)).unwrap_or(false)
        {
            out.push(message);
            if out.len() >= limit as usize { break; }
        }
    }
    out
}

/// 折叠派生消息视图（全会话视角）：
/// 取最新 compact_boundary，其摘要作为头部，之前的消息全部跳过，
/// 之后的消息原样输出。tool 配对不变量由写入侧保证（boundary 只落在配对完整边界）。
/// 派生带来源的消息视图（重放 + 折叠规则；恢复时喂给 ContextManager）。
/// 旧流（无 source 字段）按语义归位：内容含 tool_result 块 → ToolResult；
/// actor=system 的旧环境更新消息跳过（环境现为注入区，现场重采语义本就对）；
/// 其余 → User
pub fn derive_messages(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<ViewedMessage>, rusqlite::Error> {
    let events = load_events(conn, session_id)?;
    // 最新的一条「边界」决定重放起点：压缩边界（摘要 + 保留尾部）或清空边界
    //（什么都没有，从头来）
    let boundary = events.iter().rposition(|r| {
        matches!(
            &r.event,
            SessionEvent::CompactBoundary { .. } | SessionEvent::Cleared { .. }
        )
    });
    let mut out = Vec::new();
    let push = |out: &mut Vec<ViewedMessage>, r: &EventRow| {
        if let SessionEvent::Message { message, source } = &r.event {
            let source = match source {
                Some(s) => Some(*s),
                // assistant 无来源是正常形态（模型产出非输入），不进旧流归位
                None if message.role == wem_protocol::message::Role::Assistant => None,
                None => Some(classify_legacy(message, r)),
            };
            if source == Some(MessageSource::Environment) {
                return; // 旧环境消息：跳过（注入区现场重采）
            }
            out.push(ViewedMessage::new(message.clone(), source));
        }
    };
    match boundary {
        Some(idx) => {
            match &events[idx].event {
                SessionEvent::CompactBoundary { summary, retained_tail, .. } => {
                    out.push(ViewedMessage::new(summary.clone(), Some(MessageSource::Compact)));
                    // 保留尾部来自事件（boundary 之前的尾部消息无法从账本顺序区分）
                    for msg in retained_tail {
                        out.push(ViewedMessage::new(msg.clone(), None));
                    }
                }
                // 清空边界：前面全部作废，从这里往后重放
                SessionEvent::Cleared { .. } => {}
                _ => {}
            }
            for r in &events[idx + 1..] {
                push(&mut out, r);
            }
        }
        None => {
            for r in &events {
                push(&mut out, r);
            }
        }
    }
    Ok(out)
}

/// 旧流消息的来源归位（无 source 字段的事件）
fn classify_legacy(message: &Message, row: &EventRow) -> MessageSource {
    if message.content.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. })) {
        MessageSource::ToolResult
    } else if row.actor.as_deref() == Some("system") {
        MessageSource::Environment
    } else {
        MessageSource::User
    }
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
    const SELECT: &str =
        "SELECT id, workspace, title, message_count, updated_at FROM sessions";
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
pub fn list_projects(conn: &Connection) -> Result<Vec<wem_protocol::project::ChatRoom>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT workspace, COUNT(*), MAX(updated_at) FROM sessions \
         WHERE workspace != '' GROUP BY workspace ORDER BY MAX(updated_at) DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(wem_protocol::project::ChatRoom {
            workspace: row.get(0)?,
            session_count: row.get::<_, i64>(1)? as u64,
            last_active: row.get(2)?,
        })
    })?;
    rows.collect()
}

/// 删除会话（事件 + 成员 + 索引行）
pub fn delete_session(conn: &Connection, session_id: &str) -> Result<(), rusqlite::Error> {
    conn.execute("DELETE FROM session_events WHERE session_id = ?1", params![session_id])?;
    conn.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
    Ok(())
}

// ─── 崩溃修复 ────────────────────────────────────────────────────

/// 启动时修复：会话内有 loop_start 无配对 loop_end → 追加合成 loop_end(interrupted)。
/// 保证事件流语义闭合（每轮 loop 有始有终）。
pub fn repair_unclosed_turns(db: &Db) {
    let conn = crate::repo::init::lock_db(db);
    let orphan: Vec<String> = match conn.prepare(
        "SELECT DISTINCT e.session_id FROM session_events e
         WHERE e.type = ?1
           AND NOT EXISTS (
             SELECT 1 FROM session_events t
             WHERE t.session_id = e.session_id AND t.seq > e.seq AND t.type = ?2
           )",
    ) {
        Ok(mut stmt) => stmt
            .query_map(
                params![SessionEvent::LOOP_START_TYPE_NAME, SessionEvent::LOOP_END_TYPE_NAME],
                |row| row.get(0),
            )
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default(),
        Err(_) => return,
    };
    for session_id in orphan {
        let now = crate::util::now_iso();
        let _ = append(
            &conn,
            &session_id,
            Some("system"),
            &SessionEvent::LoopEnd { reason: LoopEndReason::Interrupted, agent_id: None },
            &now,
        );
        tracing::warn!("会话 {session_id} 有未闭合 loop，已合成 interrupted 收尾");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 清空边界：恢复会话时只重放清空之后的消息（/clear 的持久一半）。
    /// 只清内存不落边界，会让「界面空了、恢复后又全回来」
    #[test]
    fn cleared_boundary_resets_replay() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let msg = |text: &str| SessionEvent::Message {
            message: Message::user(text),
            source: None,
        };
        append(&conn, "s1", Some("user"), &msg("清空前的话"), "t").unwrap();
        append(
            &conn,
            "s1",
            Some("system"),
            &SessionEvent::Cleared { agent_id: None },
            "t",
        )
        .unwrap();
        append(&conn, "s1", Some("user"), &msg("清空后的话"), "t").unwrap();

        let derived = derive_messages(&conn, "s1").unwrap();
        assert_eq!(derived.len(), 1, "只该剩清空之后那条: {derived:?}");
        assert_eq!(
            derived[0].message.text_content(),
            Some("清空后的话"),
            "清空边界之前的消息不能重放回来"
        );
    }

    /// 排队输入对账：queued 未销账按序返回、claimed 销账后清空——
    /// 崩溃恢复重投的依据（02 末节）
    #[test]
    fn pending_queued_inputs_reconciles() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let queued = |id: &str, text: &str| SessionEvent::InputQueued {
            id: id.into(),
            delivery: wem_protocol::session::DeliveryMode::FollowUp,
            message: Message::user(text),
        };
        append(&conn, "s1", Some("user"), &queued("q1", "hello"), "t").unwrap();
        append(&conn, "s1", Some("user"), &queued("q2", "world"), "t").unwrap();

        let pending = pending_queued_inputs(&conn, "s1");
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].0, "q1", "按入队序");
        assert_eq!(pending[0].1.text_content(), Some("hello"));

        // q1 被消费（销账）→ 只剩 q2
        append(&conn, "s1", Some("main"), &SessionEvent::InputClaimed { ids: vec!["q1".into()] }, "t")
            .unwrap();
        let pending = pending_queued_inputs(&conn, "s1");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, "q2");
    }

    /// 物化从 Meta 读 workspace 与配置（回归：查询侧曾硬编码 'meta'，
    /// 与写入侧的 'session_meta' 漂移——workspace 永远物化成空串、
    /// 恢复读配置永远回落默认）
    #[test]
    fn materialize_reads_workspace_and_config_from_meta() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let cfg = AgentConfig { model: "m1".into(), ..Default::default() };
        append(&conn, "room-1", Some("system"), &SessionEvent::Meta {
            workspace: Some("L:\\proj".into()),
            main_agent: cfg,
        }, "t0").unwrap();
        materialize(&conn, "room-1", "t1").unwrap();
        let ws: String = conn
            .query_row("SELECT workspace FROM sessions WHERE id = ?1", params!["room-1"], |r| r.get(0))
            .unwrap();
        assert_eq!(ws, "L:\\proj", "物化的 workspace 来自 Meta 事件");

        // 恢复路径同源：last_meta 读回 workspace 与完整配置
        let (ws2, cfg2) = last_meta(&conn, "room-1").expect("meta 应可读回");
        assert_eq!(ws2.as_deref(), Some("L:\\proj"));
        assert_eq!(cfg2.model, "m1");
    }
}
