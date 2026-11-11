//! 子 agent 登记数据访问层（agents 表）
//!
//! 执行流走 agent_event_logs（agent_id），读取用 session_repo。
//! 这里只管登记：出生 insert running、状态随生命周期 update（running /
//! idle / hibernated）、释放删除。重启恢复把残留 running 标 interrupted。
//! 与 background_tasks（哑进程）解耦。

use rusqlite::params;

use crate::agent::sessions::events::HistoryEvent;
use crate::repo::Db;

/// 登记行（读出形态）
#[derive(Debug, Clone)]
pub struct AgentRow {
    pub id: String,
    pub origin_session: String,
    pub parent: String,
    pub name: String,
    pub summary: String,
    pub status: String,
    pub outcome_summary: Option<String>,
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
    name: &str,
    summary: &str,
    started_at: &str,
) {
    let conn = crate::repo::init::lock_db(db);
    let sql = "INSERT INTO agents (id, origin_session, parent, name, summary, status, started_at)
               VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)
               ON CONFLICT(id) DO NOTHING";
    if let Err(e) = conn.execute(
        sql,
        params![id, origin_session, parent, name, summary, started_at],
    ) {
        tracing::warn!("子 agent 登记失败: {e}");
    }
}

/// 更新运行态（idle / hibernated / running 等；池语义下状态是持续的，非终态）。
/// outcome_summary 记最近一轮的结果尾部
pub fn update_status(db: &Db, id: &str, status: &str, outcome_summary: &str) {
    let conn = crate::repo::init::lock_db(db);
    let sql = "UPDATE agents SET status = ?2, outcome_summary = ?3 WHERE id = ?1";
    if let Err(e) = conn.execute(sql, params![id, status, outcome_summary]) {
        tracing::warn!("子 agent 状态更新失败: {e}");
    }
}

/// 删除单个子 agent 的登记（执行流在 session_events，随会话流一并清理）
pub fn delete_agent(db: &Db, id: &str) {
    let conn = crate::repo::init::lock_db(db);
    if let Err(e) = conn.execute("DELETE FROM agents WHERE id = ?1", params![id]) {
        tracing::warn!("删除子 agent 登记失败: {e}");
    }
}

/// 释放子 Agent：追加 AgentReleased 事实，并把登记行转为 released。
/// 两步在同一个事务里完成；日志保留为归档。
pub fn release_agent(db: &Db, id: &str, event: &HistoryEvent) -> Result<(), String> {
    let conn = crate::repo::init::lock_db(db);
    let payload = serde_json::to_string(event).map_err(|e| e.to_string())?;
    let summary = match event {
        HistoryEvent::AgentReleased { summary } => summary.as_str(),
        _ => "released",
    };
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("释放子 agent 开启事务失败: {e}"))?;
    tx.execute(
        "INSERT INTO agent_event_logs (agent_id, seq, type, payload, created_at)
         SELECT ?1, COALESCE(MAX(seq), -1) + 1, ?2, ?3, ?4
           FROM agent_event_logs WHERE agent_id = ?1",
        params![id, event.type_name(), payload, crate::util::now_iso()],
    )
    .map_err(|e| format!("写入子 agent 释放事实失败: {e}"))?;
    tx.execute(
        "UPDATE agents
            SET status = 'released', settled_at = ?2,
                outcome_summary = CASE WHEN outcome_summary IS NULL OR outcome_summary = ''
                                       THEN ?3 ELSE outcome_summary END
          WHERE id = ?1 AND status != 'released'",
        params![id, crate::util::now_iso(), summary],
    )
    .map_err(|e| format!("更新子 agent 释放状态失败: {e}"))?;
    tx.commit()
        .map_err(|e| format!("提交子 agent 释放事务失败: {e}"))
}

/// 按会话查登记行（agent_log / list_agents / roster 用），启动时间倒序
pub fn list_by_session(db: &Db, session_id: &str) -> Vec<AgentRow> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = match conn.prepare(
        "SELECT id, origin_session, parent, name, summary, status, outcome_summary, started_at, settled_at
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

/// 按 id 查单行（task_terminate 校验归属用）
pub fn get(db: &Db, id: &str) -> Option<AgentRow> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = conn
        .prepare(
            "SELECT id, origin_session, parent, name, summary, status, outcome_summary, started_at, settled_at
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
        name: row.get(3)?,
        summary: row.get(4)?,
        status: row.get(5)?,
        outcome_summary: row.get(6)?,
        started_at: row.get(7)?,
        settled_at: row.get(8)?,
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

// 子 agent 的执行流不在此模块——它走 session_events（session_id = agent_id），
// 读取用 session_repo::tail_events / load_events / derive_messages。这里只管登记。

/// 会话销毁时连带删除该会话全部子 agent 的登记（执行流随 session_events 删除）
pub fn delete_by_session(db: &Db, session_id: &str) {
    let conn = crate::repo::init::lock_db(db);
    if let Err(e) = conn.execute(
        "DELETE FROM agents WHERE origin_session = ?1",
        params![session_id],
    ) {
        tracing::warn!("删除子 agent 登记失败: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_db() -> Db {
        crate::repo::init_memory_db()
    }

    #[test]
    fn insert_settle_list_roundtrip() {
        let db = mem_db();
        insert_running(&db, "a1", "s1", "main", "依赖调研", "调研依赖", "10:00:00");
        insert_running(&db, "a2", "s1", "main", "", "整理文档", "10:01:00");
        insert_running(&db, "a3", "s2", "main", "", "别的会话", "10:02:00");

        update_status(&db, "a1", "idle", "找到了 3 个候选库");

        let rows = list_by_session(&db, "s1");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "a2", "启动时间倒序");
        assert_eq!(rows[1].status, "idle");
        assert_eq!(rows[1].summary, "调研依赖");
        assert_eq!(rows[1].name, "依赖调研");
        assert_eq!(list_by_session(&db, "s2").len(), 1);

        let one = get(&db, "a3").unwrap();
        assert_eq!(one.origin_session, "s2");
        assert!(get(&db, "nope").is_none());
    }

    #[test]
    fn recover_marks_running_interrupted() {
        let db = mem_db();
        insert_running(&db, "a1", "s1", "main", "", "跑着", "10:00:00");
        insert_running(&db, "a2", "s1", "main", "", "干完", "10:00:30");
        update_status(&db, "a2", "idle", "ok");

        assert_eq!(recover_interrupted(&db), 1);
        let rows = list_by_session(&db, "s1");
        assert_eq!(
            rows.iter().find(|r| r.id == "a1").unwrap().status,
            "interrupted"
        );
        assert_eq!(rows.iter().find(|r| r.id == "a2").unwrap().status, "idle");
    }

    #[test]
    fn release_keeps_agent_log_as_archive() {
        let db = mem_db();
        insert_running(&db, "a1", "s1", "main", "", "调查依赖", "10:00:00");

        release_agent(
            &db,
            "a1",
            &crate::agent::sessions::events::HistoryEvent::AgentReleased {
                summary: "调查完成".to_string(),
            },
        )
        .unwrap();

        let row = get(&db, "a1").unwrap();
        assert_eq!(row.status, "released");
        assert_eq!(row.outcome_summary.as_deref(), Some("调查完成"));

        let events =
            crate::repo::session_repo::tail_events(&crate::repo::init::lock_db(&db), "a1", 10);
        assert!(matches!(
            events.as_slice(),
            [crate::agent::sessions::events::HistoryEvent::AgentReleased { summary }]
                if summary == "调查完成"
        ));
    }
}
