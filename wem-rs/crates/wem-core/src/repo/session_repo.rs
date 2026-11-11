//! Session 数据访问层
//!
//! Agent 行为日志（agent_event_logs）是唯一真相：本模块负责事件的追加、
//! 消息视图的折叠派生、索引行（sessions）维护与崩溃修复。
//! 老的 agent_sessions/agent_messages 全量重写模式已随 Session 模型退役。

use rusqlite::{Connection, params};

use wem_protocol::message::{ContentBlock, Message};
use wem_protocol::session::{
    AgentConfig, MessageSource, RewindPoint, RewindPointKind, SessionSummary,
};

use crate::agent::sessions::events::HistoryEvent;

/// 事件行（读出形态；payload 已解析为 HistoryEvent）
#[derive(Clone)]
pub struct EventRow {
    pub seq: i64,
    pub created_at: String,
    pub event: HistoryEvent,
}

// ─── 物化（首条用户消息时落盘）─────────────────────────────────

/// 物化会话：建 sessions 索引行（会话列表从此可见）。
/// 配置不在这里写——出生 Meta 在建会话时已入流，这里从流里读最后一条
/// Meta 拿 workspace 与配置（含出生后、首条消息前的修改）。
/// 此前 create 只存在于内存；流里有 Meta 但没聊过的会话不进列表（列表
/// 读索引行），惰性语义不变
pub fn materialize(
    conn: &Connection,
    agent_id: &str,
    session_id: &str,
    now: &str,
) -> Result<(), rusqlite::Error> {
    let (workspace, _config) = match last_definition(conn, agent_id) {
        Some((ws, cfg)) => (ws, cfg),
        None => (None, AgentConfig::default()),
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
pub fn last_definition(conn: &Connection, agent_id: &str) -> Option<(Option<String>, AgentConfig)> {
    let mut stmt = conn
        .prepare(
            "SELECT payload FROM agent_event_logs
              WHERE agent_id = ?1
                AND type IN ('agent_defined', 'session_meta', 'agent_config_updated')
              ORDER BY seq",
        )
        .ok()?;
    let payloads = stmt
        .query_map(params![agent_id], |row| row.get::<_, String>(0))
        .ok()?
        .flatten()
        .collect::<Vec<_>>();
    let mut result = None;
    for payload in payloads {
        match serde_json::from_str::<HistoryEvent>(&payload).ok()? {
            HistoryEvent::AgentDefined {
                workspace, config, ..
            } => {
                result = Some((workspace, config));
            }
            HistoryEvent::AgentConfigUpdated { config } => {
                if let Some((workspace, _)) = result {
                    result = Some((workspace, config));
                }
            }
            _ => {}
        }
    }
    result
}

// ─── 事件追加（唯一写入路径）───────────────────────────────────

/// 追加单条事件（seq 取房内 MAX+1），message 事件同步维护索引行计数与 updated_at
pub fn append(
    conn: &Connection,
    agent_id: &str,
    session_id: Option<&str>,
    event: &HistoryEvent,
    now: &str,
) -> Result<i64, rusqlite::Error> {
    let payload = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
    let tx = conn.unchecked_transaction()?;
    let seq: i64 = tx.query_row(
        "INSERT INTO agent_event_logs (agent_id, seq, type, payload, created_at)
         SELECT ?1, COALESCE(MAX(seq), -1) + 1, ?2, ?3, ?4
           FROM agent_event_logs WHERE agent_id = ?1
         RETURNING seq",
        params![agent_id, event.type_name(), payload, now],
        |row| row.get(0),
    )?;
    if let Some(session_id) = session_id {
        let session_exists = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
            [session_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !session_exists
            && let HistoryEvent::MessageAppended { message, .. } = event
            && message.source == MessageSource::User
        {
            let (workspace, _) =
                last_definition(&tx, agent_id).unwrap_or((None, AgentConfig::default()));
            tx.execute(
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
            if let HistoryEvent::MessageAppended { message, .. } = event {
                let title = first_text(message);
                tx.execute(
                    "UPDATE sessions
                        SET message_count = message_count + 1, updated_at = ?2,
                            title = CASE WHEN title = '' AND ?3 != '' THEN ?3 ELSE title END
                      WHERE id = ?1",
                    params![session_id, now, title],
                )?;
            } else {
                tx.execute(
                    "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
                    params![session_id, now],
                )?;
            }
        }
    }
    tx.commit()?;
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
        "SELECT seq, created_at, payload FROM agent_event_logs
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
        // 未知事件类型跳过（前向兼容：新版本写入的事件旧版本读取不炸）。
        // 反序列化失败要告警——静默跳过会留下孤儿 tool_use（协议 400）且无从排查
        match serde_json::from_str::<HistoryEvent>(&payload) {
            Ok(event) => out.push(EventRow {
                seq,
                created_at,
                event,
            }),
            Err(e) => {
                tracing::warn!(seq, error = %e, "session 事件反序列化失败，已跳过（schema 变更前的旧数据或损坏行）")
            }
        }
    }
    Ok(out)
}

/// 读事件流尾部 N 条（agent_log 用；seq 降序取再翻回升序）。
/// 子 agent 的流也用本函数——session_id 传 agent_id
pub fn tail_events(conn: &Connection, session_id: &str, n: usize) -> Vec<HistoryEvent> {
    let mut stmt = match conn.prepare(
        "SELECT payload FROM agent_event_logs WHERE agent_id = ?1 ORDER BY seq DESC LIMIT ?2",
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
        "SELECT EXISTS(SELECT 1 FROM agent_event_logs WHERE agent_id = ?1)",
        [session_id],
        |row| row.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

/// 流里最大的事件序号（rewind 边界校验用：回退点必须是已有事件）。
/// 无任何事件行时返回 None
pub fn max_seq(conn: &Connection, session_id: &str) -> Option<i64> {
    conn.query_row(
        "SELECT MAX(seq) FROM agent_event_logs WHERE agent_id = ?1",
        [session_id],
        |row| row.get::<_, Option<i64>>(0),
    )
    .ok()
    .flatten()
}

/// 未消费的排队输入（崩溃恢复重投用）：按 seq 重放 input_enqueued / input_claimed
/// 对账，未销账的条目按入队序返回。它们从未被处理过——重投为普通用户消息是安全的
pub fn pending_queued_inputs(conn: &Connection, session_id: &str) -> Vec<(String, Message)> {
    let mut stmt = match conn.prepare(
        "SELECT payload FROM agent_event_logs WHERE agent_id = ?1 AND type IN ('input_enqueued', 'input_claimed') ORDER BY seq",
    ) {
        Ok(s) => s,
        Err(e) => { tracing::warn!("排队输入读取失败: {e}"); return Vec::new(); }
    };
    let rows = stmt.query_map(params![session_id], |row| row.get::<_, String>(0));
    let datas = match rows {
        Ok(r) => r.flatten().collect::<Vec<_>>(),
        Err(e) => {
            tracing::warn!("排队输入读取失败: {e}");
            return Vec::new();
        }
    };
    let mut pending: Vec<(String, Message)> = Vec::new();
    for d in datas {
        match serde_json::from_str::<HistoryEvent>(&d) {
            Ok(HistoryEvent::InputEnqueued { id, message, .. }) => pending.push((id, message)),
            Ok(HistoryEvent::InputClaimed { ids }) => {
                pending.retain(|(id, _)| !ids.contains(id));
            }
            _ => {}
        }
    }
    pending
}

/// 读消息事件（展示用：只取 Message 事件，按 seq 升序分页）。offset 从 0 起。
/// 不折叠压缩/清空边界——展示要的是原始历史，不是发给模型的视图；但对话回退
/// （Rewound）要截断：回退掉的消息不再出现在当前对话里，旧行仍保留在盘上。
pub fn messages(conn: &Connection, session_id: &str, offset: i64, limit: i64) -> Vec<Message> {
    let events = match load_events(conn, session_id) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("消息读取失败: {e}");
            return Vec::new();
        }
    };
    let view = display_message_rows(&events)
        .into_iter()
        .map(|row| match &row.event {
            HistoryEvent::MessageAppended { message, .. } => message.clone(),
            _ => unreachable!("display message rows only contain message events"),
        })
        .collect::<Vec<_>>();
    view.into_iter()
        .skip(offset.max(0) as usize)
        .take(limit.max(0) as usize)
        .collect()
}

/// 检索消息（关键词模糊匹配消息文本，按 seq 升序，最多 limit 条）。
/// SQL 只取 message 事件，文本匹配在 Rust 侧做——data 列是 JSON，SQL 的
/// LIKE 会误匹配字段名，精筛必须落在文本内容上。单会话量级够用；
/// 将来要跨会话全局检索再上 FTS
pub fn search_messages(
    conn: &Connection,
    session_id: &str,
    query: &str,
    limit: i64,
) -> Vec<Message> {
    let events = match load_events(conn, session_id) {
        Ok(events) => events,
        Err(e) => {
            tracing::warn!("消息检索失败: {e}");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for row in display_message_rows(&events) {
        if let HistoryEvent::MessageAppended { message, .. } = &row.event
            && message
                .text_content()
                .map(|t| t.contains(query))
                .unwrap_or(false)
        {
            out.push(message.clone());
            if out.len() >= limit as usize {
                break;
            }
        }
    }
    out
}

/// 回退目标是否仍在当前展示视图里。已被 earlier Rewound 遮蔽的事件不能再作为
/// 新目标，否则会把已经放弃的路径复活。
pub fn rewind_target_visible(conn: &Connection, session_id: &str, target_seq: i64) -> bool {
    let Ok(events) = load_events(conn, session_id) else {
        return false;
    };
    display_message_rows(&events)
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
    let Ok(events) = load_events(conn, session_id) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in display_message_rows(&events) {
        let HistoryEvent::MessageAppended { message, .. } = &row.event else {
            continue;
        };
        if !matches!(
            message.source,
            MessageSource::User | MessageSource::Assistant
        ) {
            continue;
        }

        let Some(original_idx) = events.iter().position(|event| event.seq == row.seq) else {
            continue;
        };
        let projected = fold_messages(&events[..=original_idx]);
        if !tool_pairs_complete(&projected) {
            continue;
        }
        let prefix = if message.source == MessageSource::User {
            "用户"
        } else {
            "助手"
        };
        let preview = message.text_content().unwrap_or("（无文本预览）").trim();
        let target_seq = row.seq;
        let point = RewindPoint {
            id: format!("seq-{target_seq}"),
            kind: if message.source == MessageSource::User {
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
pub fn derive_messages(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<Message>, rusqlite::Error> {
    let events = load_events(conn, session_id)?;
    Ok(fold_messages(&events))
}

/// 截至某序号（含）的折叠派生——rewind 边界校验用（回退后的模型视角先算
/// 一遍，检查工具配对是否完整再落账）
pub fn derive_messages_up_to(
    conn: &Connection,
    session_id: &str,
    up_to_seq: i64,
) -> Result<Vec<Message>, rusqlite::Error> {
    let mut events = load_events(conn, session_id)?;
    events.retain(|e| e.seq <= up_to_seq);
    Ok(fold_messages(&events))
}

/// 折叠事件为「当前有效消息视图」。
/// 规则：Message 追加（Environment 不进模型窗口）；Cleared 清空；
/// CompactBoundary 换成摘要 + 保留尾部；Rewound 把视图回退为
/// 「截至 target_seq（含）的折叠结果」。
fn fold_messages(events: &[EventRow]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    let push = |out: &mut Vec<Message>, r: &EventRow| {
        if let HistoryEvent::MessageAppended { message, .. } = &r.event {
            if message.source == MessageSource::Environment {
                return; // 环境消息不进窗口（注入区现场重采）
            }
            out.push(message.clone());
        }
    };
    for r in events {
        match &r.event {
            HistoryEvent::MessageAppended { .. } => push(&mut out, r),
            HistoryEvent::ConversationCleared => out.clear(),
            HistoryEvent::ConversationCompacted {
                summary,
                retained_tail,
                ..
            } => {
                let mut head = summary.clone();
                head.source = MessageSource::Compact;
                out.clear();
                out.push(head);
                out.extend(retained_tail.iter().cloned());
            }
            HistoryEvent::ConversationRewound { target_seq, .. } => {
                // 回退到 target_seq 之前的折叠结果；找不到就当从头开始。
                // target_seq 恒小于本事件序号（写入侧保证），递归深度有界
                let idx = events.iter().position(|e| e.seq == *target_seq);
                out = match idx {
                    Some(i) => fold_messages(&events[..=i]),
                    None => Vec::new(),
                };
            }
            _ => {}
        }
    }
    out
}

/// 展示视图：保留原始 Message，但应用清空与 Rewound 边界；压缩不做折叠，
/// 展示仍能看到压缩前的原文。
fn display_message_rows(events: &[EventRow]) -> Vec<EventRow> {
    let mut out: Vec<EventRow> = Vec::new();
    for r in events {
        match &r.event {
            HistoryEvent::MessageAppended { .. } => out.push(r.clone()),
            HistoryEvent::ConversationRewound { target_seq, .. } => {
                let idx = events.iter().position(|e| e.seq == *target_seq);
                out = match idx {
                    Some(i) => display_message_rows(&events[..=i]),
                    None => Vec::new(),
                };
            }
            HistoryEvent::ConversationCleared => out.clear(),
            _ => {}
        }
    }
    out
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
        "DELETE FROM agent_event_logs WHERE agent_id = ?1",
        params![session_id],
    )?;
    conn.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
    Ok(())
}

pub fn delete_agent_log(conn: &Connection, agent_id: &str) -> Result<(), rusqlite::Error> {
    conn.execute(
        "DELETE FROM agent_event_logs WHERE agent_id = ?1",
        params![agent_id],
    )?;
    Ok(())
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
        let msg = |text: &str| HistoryEvent::message(Message::user(text));
        append(&conn, "s1", Some("s1"), &msg("清空前的话"), "t").unwrap();
        append(
            &conn,
            "s1",
            Some("s1"),
            &HistoryEvent::ConversationCleared,
            "t",
        )
        .unwrap();
        append(&conn, "s1", Some("s1"), &msg("清空后的话"), "t").unwrap();

        let derived = derive_messages(&conn, "s1").unwrap();
        assert_eq!(derived.len(), 1, "只该剩清空之后那条: {derived:?}");
        assert_eq!(
            derived[0].text_content(),
            Some("清空后的话"),
            "清空边界之前的消息不能重放回来"
        );

        let shown = messages(&conn, "s1", 0, 100);
        assert_eq!(shown.len(), 1, "展示和搜索同样以清空后的对话为准");
        assert!(search_messages(&conn, "s1", "清空前", 10).is_empty());
    }

    /// 排队输入对账：queued 未销账按序返回、claimed 销账后清空——
    /// 崩溃恢复重投的依据（02 末节）
    #[test]
    fn pending_queued_inputs_reconciles() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let queued = |id: &str, text: &str| HistoryEvent::InputEnqueued {
            id: id.into(),
            delivery: wem_protocol::session::DeliveryMode::FollowUp,
            message: Message::user(text),
        };
        append(&conn, "s1", Some("s1"), &queued("q1", "hello"), "t").unwrap();
        append(&conn, "s1", Some("s1"), &queued("q2", "world"), "t").unwrap();

        let pending = pending_queued_inputs(&conn, "s1");
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].0, "q1", "按入队序");
        assert_eq!(pending[0].1.text_content(), Some("hello"));

        // q1 被消费（销账）→ 只剩 q2
        append(
            &conn,
            "s1",
            Some("s1"),
            &HistoryEvent::InputClaimed {
                ids: vec!["q1".into()],
            },
            "t",
        )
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
        let cfg = AgentConfig {
            model: "m1".into(),
            ..Default::default()
        };
        append(
            &conn,
            "room-1",
            Some("room-1"),
            &HistoryEvent::AgentDefined {
                workspace: Some("L:\\proj".into()),
                parent: None,
                name: "main".into(),
                config: cfg,
            },
            "t0",
        )
        .unwrap();
        materialize(&conn, "room-1", "room-1", "t1").unwrap();
        let ws: String = conn
            .query_row(
                "SELECT workspace FROM sessions WHERE id = ?1",
                params!["room-1"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ws, "L:\\proj", "物化的 workspace 来自 Meta 事件");

        // 恢复路径同源：last_meta 读回 workspace 与完整配置
        let (ws2, cfg2) = last_definition(&conn, "room-1").expect("定义应可读回");
        assert_eq!(ws2.as_deref(), Some("L:\\proj"));
        assert_eq!(cfg2.model, "m1");
    }

    /// 对话回退：物理行全保留、有效视图截断到目标边界、回退后还能继续追加。
    /// 这是 rewind 的核心不变量——不删旧事件，只改变派生视图
    #[test]
    fn rewind_truncates_effective_history_and_keeps_physical_rows() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let msg = |text: &str| HistoryEvent::message(Message::user(text));

        let seq_a = append(&conn, "s1", Some("s1"), &msg("A"), "t").unwrap();
        let seq_b = append(&conn, "s1", Some("s1"), &msg("B"), "t").unwrap();
        let seq_c = append(&conn, "s1", Some("s1"), &msg("C"), "t").unwrap();
        // 回退到 B（含），把 C 回退掉
        append(
            &conn,
            "s1",
            Some("s1"),
            &HistoryEvent::ConversationRewound {
                target_seq: seq_b,
                snapshot_point: None,
                reason: "undo".into(),
            },
            "t",
        )
        .unwrap();
        // 回退后继续追加：D 应该接在 B 之后
        let seq_d = append(&conn, "s1", Some("s1"), &msg("D"), "t").unwrap();

        // 有效视图 = A, B, D（C 被回退掉，D 续上）
        let derived = derive_messages(&conn, "s1").unwrap();
        let texts: Vec<&str> = derived.iter().filter_map(|m| m.text_content()).collect();
        assert_eq!(
            texts,
            vec!["A", "B", "D"],
            "回退后有效视图不对: {derived:?}"
        );

        // 物理行全保留：5 条都在（A/B/C/Rewound/D）
        let events = load_events(&conn, "s1").unwrap();
        assert_eq!(events.len(), 5, "旧事件不得物理删除");
        assert!(events.iter().any(|e| e.seq == seq_a));
        assert!(events.iter().any(|e| e.seq == seq_b));
        assert!(events.iter().any(|e| e.seq == seq_c), "被回退的 C 仍在盘上");

        // 展示视图也截断（不展示被回退掉的 C）
        let shown = messages(&conn, "s1", 0, 100);
        let shown_texts: Vec<&str> = shown.iter().filter_map(|m| m.text_content()).collect();
        assert_eq!(
            shown_texts,
            vec!["A", "B", "D"],
            "展示视图也要截断: {shown:?}"
        );

        // 搜索与回退目标都基于当前有效视图：C 物理存在，但不能被找回或复活
        assert!(search_messages(&conn, "s1", "C", 10).is_empty());
        assert_eq!(search_messages(&conn, "s1", "D", 10).len(), 1);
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
        let use_msg = Message {
            source: wem_protocol::session::MessageSource::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "file_read".into(),
                input: serde_json::json!({}),
            }],
        };
        let result_msg = Message {
            source: wem_protocol::session::MessageSource::ToolResult,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: vec![ContentBlock::Text { text: "ok".into() }],
                is_error: false,
            }],
        };
        append(
            &conn,
            "s1",
            Some("s1"),
            &HistoryEvent::MessageAppended {
                message: Message::user("hi"),
                cause: None,
            },
            "t",
        )
        .unwrap();
        let seq_use = append(
            &conn,
            "s1",
            Some("s1"),
            &HistoryEvent::message(use_msg),
            "t",
        )
        .unwrap();
        let seq_result = append(
            &conn,
            "s1",
            Some("s1"),
            &HistoryEvent::MessageAppended {
                message: result_msg,
                cause: None,
            },
            "t",
        )
        .unwrap();

        // 截到 tool_use 之后、tool_result 之前 → 孤儿 tool_use，不完整
        let mid = derive_messages_up_to(&conn, "s1", seq_use).unwrap();
        assert!(!tool_pairs_complete(&mid), "截在配对中间应判不完整");
        // 截到 tool_result 之后 → 完整
        let whole = derive_messages_up_to(&conn, "s1", seq_result).unwrap();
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
        let msg = |text: &str| HistoryEvent::message(Message::user(text));

        let seq_a = append(&conn, "s1", Some("s1"), &msg("A"), "t").unwrap();
        let seq_b = append(&conn, "s1", Some("s1"), &msg("B"), "t").unwrap();
        let seq_c = append(&conn, "s1", Some("s1"), &msg("C"), "t").unwrap();
        append(
            &conn,
            "s1",
            Some("s1"),
            &HistoryEvent::ConversationRewound {
                target_seq: seq_b,
                snapshot_point: None,
                reason: "undo".into(),
            },
            "t",
        )
        .unwrap();
        append(&conn, "s1", Some("s1"), &msg("D"), "t").unwrap();
        // 再回退到 A：A/B/C/D 全被截掉，只剩 A
        append(
            &conn,
            "s1",
            Some("s1"),
            &HistoryEvent::ConversationRewound {
                target_seq: seq_a,
                snapshot_point: None,
                reason: "further".into(),
            },
            "t",
        )
        .unwrap();

        let derived = derive_messages(&conn, "s1").unwrap();
        let texts: Vec<&str> = derived.iter().filter_map(|m| m.text_content()).collect();
        assert_eq!(texts, vec!["A"], "多条回退按序折叠: {derived:?}");
        assert!(seq_c > seq_b, "测试前提：seq 单调递增");
    }
}
