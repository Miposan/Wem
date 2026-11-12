//! BackgroundTask 数据访问层 — 后台 bash 的登记（编队登记的哑进程一类）
//!
//! 出生 insert running、落定 settle；daemon 启动恢复把残留 running 标
//! interrupted（进程随旧 daemon 已死）。智能后台单元（Sub agent）不走本表
//! ——登记在 agents 表

use rusqlite::params;

use crate::repo::Db;

/// 登记行（读出形态）
#[derive(Debug, Clone)]
pub struct BackgroundTaskRow {
    pub id: String,
    pub origin_session: String,
    pub origin_agent: String,
    pub summary: String,
    pub status: String,
    pub started_at: String,
    pub settled_at: Option<String>,
    pub outcome_summary: Option<String>,
}

/// 出生登记：插入 running 行
pub fn insert_running(
    db: &Db,
    id: &str,
    origin_session: &str,
    origin_agent: &str,
    summary: &str,
    started_at: &str,
) {
    let conn = crate::repo::init::lock_db(db);
    let sql = "INSERT INTO background_tasks (id, origin_session, origin_agent, summary, status, started_at)
               VALUES (?1, ?2, ?3, ?4, 'running', ?5)
               ON CONFLICT(id) DO NOTHING";
    if let Err(e) = conn.execute(
        sql,
        params![id, origin_session, origin_agent, summary, started_at],
    ) {
        tracing::warn!("后台任务登记失败: {e}");
    }
}

/// 落定：状态 + 结局说明 + 时间戳
pub fn settle(db: &Db, id: &str, status: &str, outcome_summary: &str, settled_at: &str) {
    let conn = crate::repo::init::lock_db(db);
    let sql = "UPDATE background_tasks
               SET status = ?2, outcome_summary = ?3, settled_at = ?4
               WHERE id = ?1";
    if let Err(e) = conn.execute(sql, params![id, status, outcome_summary, settled_at]) {
        tracing::warn!("后台任务落定登记失败: {e}");
    }
}

/// 启动恢复：残留 running → interrupted（进程随旧 daemon 已死）。
/// 返回恢复的行数（日志用）
pub fn recover_interrupted(db: &Db) -> usize {
    let conn = crate::repo::init::lock_db(db);
    let now = crate::util::now_iso();
    match conn.execute(
        "UPDATE background_tasks
         SET status = 'interrupted', outcome_summary = 'daemon 重启', settled_at = ?1
         WHERE status = 'running'",
        params![now],
    ) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("后台任务恢复标记失败: {e}");
            0
        }
    }
}

/// 删一个会话的全部登记行（会话销毁：会话亡了就是无主数据）
pub fn delete_by_session(db: &Db, session_id: &str) {
    let conn = crate::repo::init::lock_db(db);
    if let Err(e) = conn.execute(
        "DELETE FROM background_tasks WHERE origin_session = ?1",
        params![session_id],
    ) {
        tracing::warn!("后台任务登记删除失败: {e}");
    }
}

/// 删除多条已被内存登记表淘汰的终态行。
pub fn delete_many(db: &Db, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let conn = crate::repo::init::lock_db(db);
    for id in ids {
        if let Err(e) = conn.execute("DELETE FROM background_tasks WHERE id = ?1", params![id]) {
            tracing::warn!("后台任务登记淘汰失败: {e}");
        }
    }
}

/// 按会话查登记行（编队枚举：Session::roster 用），启动时间倒序
pub fn list_by_session(db: &Db, session_id: &str) -> Result<Vec<BackgroundTaskRow>, String> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = conn
        .prepare(
            "SELECT id, origin_session, origin_agent, summary, status, started_at, settled_at, outcome_summary
             FROM background_tasks WHERE origin_session = ?1
             ORDER BY started_at DESC",
        )
        .map_err(|error| format!("后台任务查询失败: {error}"))?;
    let rows = stmt
        .query_map(params![session_id], |row| {
            Ok(BackgroundTaskRow {
                id: row.get(0)?,
                origin_session: row.get(1)?,
                origin_agent: row.get(2)?,
                summary: row.get(3)?,
                status: row.get(4)?,
                started_at: row.get(5)?,
                settled_at: row.get(6)?,
                outcome_summary: row.get(7)?,
            })
        })
        .map_err(|error| format!("后台任务查询失败: {error}"))?;
    rows.map(|row| row.map_err(|error| format!("后台任务行读取失败: {error}")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// init_memory_db 已建全部表（含 background_tasks）
    fn mem_db() -> Db {
        crate::repo::init_memory_db()
    }

    #[test]
    fn insert_settle_list_roundtrip() {
        let db = mem_db();
        insert_running(
            &db,
            "t1",
            "s1",
            "main",
            "cargo build",
            "2026-09-23T10:00:00",
        );
        insert_running(
            &db,
            "t2",
            "s1",
            "sub-1",
            "cargo test",
            "2026-09-23T10:01:00",
        );
        insert_running(
            &db,
            "t3",
            "s2",
            "main",
            "other session",
            "2026-09-23T10:02:00",
        );

        settle(&db, "t1", "done", "exit 0", "2026-09-23T10:05:00");

        let rows = list_by_session(&db, "s1").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "t2", "启动时间倒序");
        assert_eq!(rows[1].id, "t1");
        assert_eq!(rows[1].status, "done");
        assert_eq!(rows[1].settled_at.as_deref(), Some("2026-09-23T10:05:00"));
        assert_eq!(list_by_session(&db, "s2").unwrap().len(), 1);
    }

    #[test]
    fn recover_marks_running_interrupted() {
        let db = mem_db();
        insert_running(
            &db,
            "t1",
            "s1",
            "main",
            "cargo build",
            "2026-09-23T10:00:00",
        );
        settle(&db, "t2", "done", "exit 0", "2026-09-23T10:01:00");
        // t2 没插入过（settle 落空）——先补一条 running 再落定，凑两条记录
        insert_running(&db, "t2", "s1", "main", "cargo test", "2026-09-23T10:00:30");
        settle(&db, "t2", "done", "exit 0", "2026-09-23T10:01:00");

        let n = recover_interrupted(&db);
        assert_eq!(n, 1, "只有 running 的 t1 被恢复标记");
        let rows = list_by_session(&db, "s1").unwrap();
        let t1 = rows.iter().find(|r| r.id == "t1").unwrap();
        assert_eq!(t1.status, "interrupted");
        let t2 = rows.iter().find(|r| r.id == "t2").unwrap();
        assert_eq!(t2.status, "done", "已落定的不受恢复影响");
    }
}
