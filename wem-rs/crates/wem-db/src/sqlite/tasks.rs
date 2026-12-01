//! background_tasks 表的 SQL：后台 bash 的登记（编队登记的哑进程一类）。

use rusqlite::{Connection, params};

use crate::RepoError;
use crate::rows::BackgroundTaskRow;

/// 出生登记：插入 running 行；同 id 已有则不动
pub(super) fn insert_running(
    conn: &Connection,
    id: &str,
    origin_session: &str,
    origin_agent: &str,
    summary: &str,
    started_at: &str,
) -> Result<(), RepoError> {
    conn.execute(
        "INSERT INTO background_tasks (id, origin_session, origin_agent, summary, status, started_at)
               VALUES (?1, ?2, ?3, ?4, 'running', ?5)
               ON CONFLICT(id) DO NOTHING",
        params![id, origin_session, origin_agent, summary, started_at],
    )?;
    Ok(())
}

/// 落定：状态 + 结局说明 + 时间戳
pub(super) fn settle(
    conn: &Connection,
    id: &str,
    status: &str,
    outcome_summary: &str,
    settled_at: &str,
) -> Result<(), RepoError> {
    conn.execute(
        "UPDATE background_tasks
               SET status = ?2, outcome_summary = ?3, settled_at = ?4
               WHERE id = ?1",
        params![id, status, outcome_summary, settled_at],
    )?;
    Ok(())
}

/// 启动恢复：残留 running → interrupted（进程随旧 daemon 已死）
pub(super) fn recover_interrupted(conn: &Connection, now: &str) -> Result<usize, RepoError> {
    Ok(conn.execute(
        "UPDATE background_tasks
         SET status = 'interrupted', outcome_summary = 'daemon 重启', settled_at = ?1
         WHERE status = 'running'",
        params![now],
    )?)
}

/// 删除多条已被内存登记表淘汰的终态行；单条失败只记日志，不影响其余
pub(super) fn delete_many(conn: &Connection, ids: &[String]) -> Result<(), RepoError> {
    for id in ids {
        if let Err(error) = conn.execute("DELETE FROM background_tasks WHERE id = ?1", params![id])
        {
            tracing::warn!("后台任务登记淘汰失败: {error}");
        }
    }
    Ok(())
}

/// 按会话查登记行（编队枚举：Session::roster 用），启动时间倒序
pub(super) fn list_by_session(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<BackgroundTaskRow>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT id, origin_session, origin_agent, summary, status, started_at, settled_at, outcome_summary
         FROM background_tasks WHERE origin_session = ?1
         ORDER BY started_at DESC",
    )?;
    let rows = stmt.query_map(params![session_id], |row| {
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
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
