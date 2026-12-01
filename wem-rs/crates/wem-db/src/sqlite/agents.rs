//! agents 表的 SQL：主/子 agent 的登记、配置、状态与释放。

use rusqlite::{Connection, OptionalExtension, params};

use crate::RepoError;
use crate::rows::AgentRow;
use crate::store::NewAgent;

/// 登记子 agent：已有行（同 id 重新出生）则更新状态、配置与时间
pub(super) fn upsert_sub_agent(
    conn: &Connection,
    agent: NewAgent<'_>,
    started_at: &str,
) -> Result<(), RepoError> {
    conn.execute(
        "INSERT INTO agents (
             id, origin_session, parent, kind, name, summary, status,
             config, started_at, updated_at
         ) VALUES (?1, ?2, ?3, 'sub', ?4, ?5, 'running', ?6, ?7, ?7)
         ON CONFLICT(id) DO UPDATE SET
             status = excluded.status,
             config = excluded.config,
             updated_at = excluded.updated_at",
        params![
            agent.id,
            agent.origin_session,
            agent.parent,
            agent.name,
            agent.summary,
            agent.config,
            started_at
        ],
    )?;
    Ok(())
}

/// 登记主 agent：已有行则更新归属、配置与时间
pub(super) fn upsert_main_agent(
    conn: &Connection,
    id: &str,
    session_id: &str,
    config: &str,
    now: &str,
) -> Result<(), RepoError> {
    conn.execute(
        "INSERT INTO agents (
            id, origin_session, parent, kind, name, summary, status,
            config, started_at, updated_at
         ) VALUES (?1, ?2, '', 'main', 'main', '', 'idle', ?3, ?4, ?4)
         ON CONFLICT(id) DO UPDATE SET
            origin_session = excluded.origin_session,
            kind = 'main',
            config = excluded.config,
            updated_at = excluded.updated_at",
        params![id, session_id, config, now],
    )?;
    Ok(())
}

/// 换配置，交回改动的行数（0 = 没有登记行）
pub(super) fn set_agent_config(
    conn: &Connection,
    id: &str,
    config: &str,
    now: &str,
) -> Result<usize, RepoError> {
    Ok(conn.execute(
        "UPDATE agents SET config = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, config, now],
    )?)
}

/// 登记配置的 JSON：没有行是 None，行在但读不出来是 Err
pub(super) fn agent_config(conn: &Connection, id: &str) -> Result<Option<String>, RepoError> {
    Ok(conn
        .query_row("SELECT config FROM agents WHERE id = ?1", [id], |row| {
            row.get::<_, String>(0)
        })
        .optional()?)
}

pub(super) fn agent_exists(conn: &Connection, id: &str) -> Result<bool, RepoError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE id = ?1)",
        [id],
        |row| row.get::<_, bool>(0),
    )?)
}

pub(super) fn update_agent_status(
    conn: &Connection,
    id: &str,
    status: &str,
    outcome_summary: &str,
    now: &str,
) -> Result<(), RepoError> {
    conn.execute(
        "UPDATE agents SET status = ?2, outcome_summary = ?3, updated_at = ?4 WHERE id = ?1",
        params![id, status, outcome_summary, now],
    )?;
    Ok(())
}

pub(super) fn update_agent_summary(
    conn: &Connection,
    id: &str,
    status: &str,
    summary: &str,
    outcome_summary: &str,
    now: &str,
) -> Result<(), RepoError> {
    conn.execute(
        "UPDATE agents
            SET summary = ?2, status = ?3, outcome_summary = ?4, updated_at = ?5
          WHERE id = ?1",
        params![id, summary, status, outcome_summary, now],
    )?;
    Ok(())
}

/// 释放子 agent：先清它的排队输入，再置 released；日志保留为归档。自带事务
pub(super) fn release_agent(
    conn: &Connection,
    id: &str,
    summary: &str,
    now: &str,
) -> Result<(), RepoError> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM agent_inputs WHERE agent_id = ?1", [id])?;
    tx.execute(
        "UPDATE agents
            SET status = 'released', settled_at = ?2,
                updated_at = ?2,
                outcome_summary = CASE WHEN outcome_summary IS NULL OR outcome_summary = ''
                                       THEN ?3 ELSE outcome_summary END
          WHERE id = ?1 AND status != 'released'",
        params![id, now, summary],
    )?;
    tx.commit()?;
    Ok(())
}

/// 按会话查登记行，启动时间倒序
pub(super) fn agents_in_session(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<AgentRow>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT id, origin_session, parent, kind, name, summary, status, outcome_summary, started_at, settled_at
         FROM agents WHERE origin_session = ?1 ORDER BY started_at DESC",
    )?;
    let rows = stmt.query_map(params![session_id], |row| {
        Ok(AgentRow {
            id: row.get(0)?,
            origin_session: row.get(1)?,
            parent: row.get(2)?,
            kind: row.get(3)?,
            name: row.get(4)?,
            summary: row.get(5)?,
            status: row.get(6)?,
            outcome_summary: row.get(7)?,
            started_at: row.get(8)?,
            settled_at: row.get(9)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// 启动恢复：残留 running 的子 agent → interrupted（执行随旧 daemon 已死）
pub(super) fn recover_interrupted_agents(conn: &Connection, now: &str) -> Result<usize, RepoError> {
    Ok(conn.execute(
        "UPDATE agents SET status = 'interrupted', outcome_summary = 'daemon 重启',
                           settled_at = ?1, updated_at = ?1
         WHERE kind = 'sub' AND status = 'running'",
        params![now],
    )?)
}
