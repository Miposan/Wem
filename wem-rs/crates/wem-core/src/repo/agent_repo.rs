//! 子 agent 数据访问层 — 登记（agents 表）+ 执行存档（agent_events 表）
//!
//! 出生 insert running、落定 settle；存档逐事件追加（与 session_events
//! 同构，复用 SessionEvent 载荷）。重启恢复把残留 running 标 interrupted。
//! 与 background_tasks（哑进程）解耦，见 docs/agent-loop/05。

use rusqlite::params;

use crate::agent::session::events::SessionEvent;
use crate::repo::Db;

/// 登记行（读出形态）
#[derive(Debug, Clone)]
pub struct AgentRow {
    pub id: String,
    pub origin_session: String,
    pub parent: String,
    pub summary: String,
    pub status: String,
    pub started_at: String,
    pub settled_at: Option<String>,
}

// ─── 登记 ──────────────────────────────────────────────────────

/// 出生登记：插入 running 行
pub fn insert_running(
    db: &Db,
    id: &str,
    origin_session: &str,
    parent: &str,
    summary: &str,
    started_at: &str,
) {
    let conn = crate::repo::init::lock_db(db);
    let sql = "INSERT INTO agents (id, origin_session, parent, summary, status, started_at)
               VALUES (?1, ?2, ?3, ?4, 'running', ?5)
               ON CONFLICT(id) DO NOTHING";
    if let Err(e) = conn.execute(sql, params![id, origin_session, parent, summary, started_at]) {
        tracing::warn!("子 agent 登记失败: {e}");
    }
}

/// 落定：状态 + 结果摘要 + 时间戳
pub fn settle(db: &Db, id: &str, status: &str, outcome_summary: &str, settled_at: &str) {
    let conn = crate::repo::init::lock_db(db);
    let sql = "UPDATE agents SET status = ?2, outcome_summary = ?3, settled_at = ?4
               WHERE id = ?1";
    if let Err(e) = conn.execute(sql, params![id, status, outcome_summary, settled_at]) {
        tracing::warn!("子 agent 落定登记失败: {e}");
    }
}

/// 按会话查登记行（agent_log / list_agents / roster 用），启动时间倒序
pub fn list_by_session(db: &Db, session_id: &str) -> Vec<AgentRow> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = match conn.prepare(
        "SELECT id, origin_session, parent, summary, status, started_at, settled_at
         FROM agents WHERE origin_session = ?1 ORDER BY started_at DESC",
    ) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("子 agent 查询失败: {e}");
            return Vec::new();
        }
    };
    let rows = stmt.query_map(params![session_id], map_agent_row);
    rows.map(|r| r.flatten().collect()).unwrap_or_default()
}

/// 按 id 查单行（cancel_agent 校验归属用）
pub fn get(db: &Db, id: &str) -> Option<AgentRow> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = conn
        .prepare(
            "SELECT id, origin_session, parent, summary, status, started_at, settled_at
             FROM agents WHERE id = ?1",
        )
        .ok()?;
    stmt.query_map(params![id], map_agent_row)
        .ok()?
        .next()?
        .ok()
}

fn map_agent_row(row: &rusqlite::Row) -> rusqlite::Result<AgentRow> {
    Ok(AgentRow {
        id: row.get(0)?,
        origin_session: row.get(1)?,
        parent: row.get(2)?,
        summary: row.get(3)?,
        status: row.get(4)?,
        started_at: row.get(5)?,
        settled_at: row.get(6)?,
    })
}

/// 启动恢复：残留 running → interrupted（执行随旧 daemon 已死）。返回恢复行数
pub fn recover_interrupted(db: &Db) -> usize {
    let conn = crate::repo::init::lock_db(db);
    let now = crate::util::now_iso();
    match conn.execute(
        "UPDATE agents SET status = 'interrupted', outcome_summary = 'daemon 重启', settled_at = ?1
         WHERE status = 'running'",
        params![now],
    ) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("子 agent 恢复标记失败: {e}");
            0
        }
    }
}



// ─── 执行存档 ──────────────────────────────────────────────────

/// 存档追加（子 agent 的事件逐条落；与 session_events 同构）
pub fn append_event(db: &Db, agent_id: &str, actor: &str, event: &SessionEvent) {
    let conn = crate::repo::init::lock_db(db);
    let seq: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(seq), -1) + 1 FROM agent_events WHERE agent_id = ?1",
            params![agent_id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
    let now = crate::util::now_iso();
    if let Err(e) = conn.execute(
        "INSERT INTO agent_events (agent_id, seq, type, actor, data, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![agent_id, seq, event.type_name(), actor, data, now],
    ) {
        tracing::warn!("子 agent 存档追加失败: {e}");
    }
}

/// 读存档尾部 N 条（agent_log 用；seq 降序取再翻回升序）
pub fn tail_events(db: &Db, agent_id: &str, n: usize) -> Vec<SessionEvent> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = match conn.prepare(
        "SELECT data FROM agent_events WHERE agent_id = ?1 ORDER BY seq DESC LIMIT ?2",
    ) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("存档读取失败: {e}");
            return Vec::new();
        }
    };
    let rows = stmt.query_map(params![agent_id, n as i64], |row| {
        row.get::<_, String>(0)
    });
    let datas = match rows {
        Ok(rows) => rows.flatten().collect::<Vec<_>>(),
        Err(e) => {
            tracing::warn!("存档读取失败: {e}");
            return Vec::new();
        }
    };
    datas
        .into_iter()
        .rev()
        .filter_map(|d| {
            serde_json::from_str(&d)
                .map_err(|e| tracing::warn!("子 agent 存档反序列化失败: {e}"))
                .ok()
        })
        .collect()
}

/// 会话销毁时连带删除该会话全部子 agent 的登记与存档（不留孤儿数据）
pub fn delete_by_session(db: &Db, session_id: &str) {
    let conn = crate::repo::init::lock_db(db);
    // 先收集 id 再删两表（agent_events 无会话列，按 id 逐个删）
    let ids: Vec<String> = {
        let mut stmt = match conn.prepare("SELECT id FROM agents WHERE origin_session = ?1") {
            Ok(s) => s,
            Err(_) => return,
        };
        stmt.query_map(params![session_id], |row| row.get::<_, String>(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    };
    if let Err(e) = conn.execute("DELETE FROM agents WHERE origin_session = ?1", params![session_id]) {
        tracing::warn!("删除子 agent 登记失败: {e}");
    }
    for id in ids {
        if let Err(e) = conn.execute("DELETE FROM agent_events WHERE agent_id = ?1", params![id]) {
            tracing::warn!("删除子 agent 存档失败: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::session::events::LoopEndReason;
    use wem_protocol::message::Message;

    fn mem_db() -> Db {
        crate::repo::init_memory_db()
    }

    #[test]
    fn insert_settle_list_roundtrip() {
        let db = mem_db();
        insert_running(&db, "a1", "s1", "main", "调研依赖", "10:00:00");
        insert_running(&db, "a2", "s1", "main", "整理文档", "10:01:00");
        insert_running(&db, "a3", "s2", "main", "别的会话", "10:02:00");

        settle(&db, "a1", "done", "找到了 3 个候选库", "10:05:00");

        let rows = list_by_session(&db, "s1");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "a2", "启动时间倒序");
        assert_eq!(rows[1].status, "done");
        assert_eq!(rows[1].summary, "调研依赖");
        assert_eq!(list_by_session(&db, "s2").len(), 1);

        let one = get(&db, "a3").unwrap();
        assert_eq!(one.origin_session, "s2");
        assert!(get(&db, "nope").is_none());
    }

    #[test]
    fn recover_marks_running_interrupted() {
        let db = mem_db();
        insert_running(&db, "a1", "s1", "main", "跑着", "10:00:00");
        insert_running(&db, "a2", "s1", "main", "干完", "10:00:30");
        settle(&db, "a2", "done", "ok", "10:01:00");

        assert_eq!(recover_interrupted(&db), 1);
        let rows = list_by_session(&db, "s1");
        assert_eq!(rows.iter().find(|r| r.id == "a1").unwrap().status, "interrupted");
        assert_eq!(rows.iter().find(|r| r.id == "a2").unwrap().status, "done");
    }

    #[test]
    fn archive_append_and_tail() {
        let db = mem_db();
        for i in 0..5 {
            append_event(&db, "a1", "main", &SessionEvent::Message {
                message: Message::user(format!("m{i}")),
                source: Some(wem_protocol::session::MessageSource::User),
            });
        }
        append_event(&db, "a1", "main", &SessionEvent::LoopEnd {
            reason: LoopEndReason::Completed,
            agent_id: Some("a1".into()),
        });

        let tail = tail_events(&db, "a1", 3);
        assert_eq!(tail.len(), 3);
        // 尾部 = m3 m4 loop_end（升序）
        assert!(matches!(&tail[2], SessionEvent::LoopEnd { .. }));
        assert!(matches!(&tail[0], SessionEvent::Message { message, .. } if message.text_content().unwrap().contains("m3")));
    }
}
