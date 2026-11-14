//! 子 agent 登记数据访问层（agents 表）
//!
//! 执行流走 agent_messages（agent_id），读取用 session_repo。
//! 这里只管登记：出生 insert running、状态随生命周期 update（running /
//! idle / hibernated）、释放删除。重启恢复把残留 running 标 interrupted。
//! 与 background_tasks（哑进程）解耦。

use rusqlite::params;

use crate::repo::Db;
use wem_protocol::message::Message;
use wem_protocol::session::AgentConfig;

/// 登记行（读出形态）
#[derive(Debug, Clone)]
pub struct AgentRow {
    pub id: String,
    pub origin_session: String,
    pub parent: String,
    pub kind: String,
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
    name: &str,
    summary: &str,
    config: &AgentConfig,
    started_at: &str,
) -> Result<(), String> {
    let conn = crate::repo::init::lock_db(db);
    let config = serde_json::to_string(config).map_err(|e| e.to_string())?;
    let parent = wem_protocol::session::main_agent_key(origin_session);
    let sql = "INSERT INTO agents (
                   id, origin_session, parent, kind, name, summary, status,
                   config, started_at, updated_at
               ) VALUES (?1, ?2, ?3, 'sub', ?4, ?5, 'running', ?6, ?7, ?7)
               ON CONFLICT(id) DO UPDATE SET
                   status = excluded.status,
                   config = excluded.config,
                   updated_at = excluded.updated_at";
    conn.execute(
        sql,
        params![
            id,
            origin_session,
            parent,
            name,
            summary,
            config,
            started_at
        ],
    )
    .map_err(|e| format!("子 agent 登记失败: {e}"))?;
    Ok(())
}

pub struct SubAgentStart<'a> {
    pub id: &'a str,
    pub origin_session: &'a str,
    pub name: &'a str,
    pub summary: &'a str,
    pub config: &'a AgentConfig,
    pub initial_messages: &'a [Message],
    pub started_at: &'a str,
}

/// 原子地登记子 agent 并写入它的初始对话。调用方在事务成功后才把实体
/// 放入内存成员表，因此失败不会留下只有登记行或只有日志的半出生状态。
pub fn start_sub_agent(db: &Db, start: SubAgentStart<'_>) -> Result<(), String> {
    let conn = crate::repo::init::lock_db(db);
    let tx = conn
        .unchecked_transaction()
        .map_err(|error| format!("子 agent 出生事务开启失败: {error}"))?;
    let config = serde_json::to_string(start.config).map_err(|error| error.to_string())?;
    let parent = wem_protocol::session::main_agent_key(start.origin_session);
    tx.execute(
        "INSERT INTO agents (
             id, origin_session, parent, kind, name, summary, status,
             config, started_at, updated_at
         ) VALUES (?1, ?2, ?3, 'sub', ?4, ?5, 'running', ?6, ?7, ?7)
         ON CONFLICT(id) DO UPDATE SET
             status = excluded.status,
             config = excluded.config,
             updated_at = excluded.updated_at",
        params![
            start.id,
            start.origin_session,
            parent,
            start.name,
            start.summary,
            config,
            start.started_at
        ],
    )
    .map_err(|error| format!("子 agent 登记失败: {error}"))?;
    for message in start.initial_messages {
        crate::repo::session_repo::append_in_transaction(
            &tx,
            start.id,
            None,
            message,
            start.started_at,
        )
        .map_err(|error| format!("子 agent 初始对话写入失败: {error}"))?;
    }
    tx.commit()
        .map_err(|error| format!("子 agent 出生事务提交失败: {error}"))
}

pub fn insert_main(
    db: &Db,
    id: &str,
    session_id: &str,
    config: &AgentConfig,
) -> Result<(), String> {
    let conn = crate::repo::init::lock_db(db);
    let config = serde_json::to_string(config).map_err(|e| e.to_string())?;
    let now = crate::util::now_iso();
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
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn set_config(db: &Db, id: &str, config: &AgentConfig) -> Result<(), String> {
    let conn = crate::repo::init::lock_db(db);
    let config = serde_json::to_string(config).map_err(|e| e.to_string())?;
    let changed = conn
        .execute(
            "UPDATE agents SET config = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, config, crate::util::now_iso()],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err(format!("Agent {id} 不在当前状态表"));
    }
    Ok(())
}

pub fn get_config(db: &Db, id: &str) -> Option<AgentConfig> {
    let conn = crate::repo::init::lock_db(db);
    get_config_conn(&conn, id)
}

pub fn get_config_conn(conn: &rusqlite::Connection, id: &str) -> Option<AgentConfig> {
    let config = conn
        .query_row("SELECT config FROM agents WHERE id = ?1", [id], |row| {
            row.get::<_, String>(0)
        })
        .ok()?;
    serde_json::from_str(&config).ok()
}

pub fn exists_conn(conn: &rusqlite::Connection, id: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE id = ?1)",
        [id],
        |row| row.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

/// 更新运行态（idle / hibernated / running 等；池语义下状态是持续的，非终态）。
/// outcome_summary 记最近一轮的结果尾部
pub fn update_status(db: &Db, id: &str, status: &str, outcome_summary: &str) {
    if let Err(error) = update_status_checked(db, id, status, outcome_summary) {
        tracing::warn!("子 agent 状态更新失败: {error}");
    }
}

/// 更新任务摘要和运行态。子 Agent 在收到新一轮任务时使用。
pub fn update_summary_and_status(
    db: &Db,
    id: &str,
    status: &str,
    summary: &str,
    outcome_summary: &str,
) {
    let conn = crate::repo::init::lock_db(db);
    if let Err(error) = conn.execute(
        "UPDATE agents
            SET summary = ?2, status = ?3, outcome_summary = ?4, updated_at = ?5
          WHERE id = ?1",
        params![id, summary, status, outcome_summary, crate::util::now_iso()],
    ) {
        tracing::warn!("子 agent 任务摘要更新失败: {error}");
    }
}

/// 与 update_status 相同的单行状态迁移，但把错误交回事务调用方。
/// 启动/投递回滚需要知道持久状态是否真的退回。
pub fn update_status_checked(
    db: &Db,
    id: &str,
    status: &str,
    outcome_summary: &str,
) -> Result<(), String> {
    let conn = crate::repo::init::lock_db(db);
    let sql = "UPDATE agents SET status = ?2, outcome_summary = ?3, updated_at = ?4 WHERE id = ?1";
    conn.execute(
        sql,
        params![id, status, outcome_summary, crate::util::now_iso()],
    )
    .map(|_| ())
    .map_err(|e| format!("子 agent 状态更新失败: {e}"))
}

/// 释放子 Agent：只更新当前状态，不写消息历史。日志保留为归档。
pub fn release_agent(db: &Db, id: &str, summary: &str) -> Result<(), String> {
    let conn = crate::repo::init::lock_db(db);
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("释放子 agent 开启事务失败: {e}"))?;
    tx.execute("DELETE FROM agent_inputs WHERE agent_id = ?1", [id])
        .map_err(|e| format!("清理子 agent 待处理输入失败: {e}"))?;
    tx.execute(
        "UPDATE agents
            SET status = 'released', settled_at = ?2,
                updated_at = ?2,
                outcome_summary = CASE WHEN outcome_summary IS NULL OR outcome_summary = ''
                                       THEN ?3 ELSE outcome_summary END
          WHERE id = ?1 AND status != 'released'",
        params![id, crate::util::now_iso(), summary],
    )
    .map_err(|e| format!("更新子 agent 释放状态失败: {e}"))?;
    tx.commit()
        .map_err(|e| format!("提交子 agent 释放事务失败: {e}"))?;
    Ok(())
}

/// 按会话查登记行（成员恢复与任务投影用），启动时间倒序
pub fn list_by_session(db: &Db, session_id: &str) -> Result<Vec<AgentRow>, String> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = conn
        .prepare(
            "SELECT id, origin_session, parent, kind, name, summary, status, outcome_summary, started_at, settled_at
             FROM agents WHERE origin_session = ?1 ORDER BY started_at DESC",
        )
        .map_err(|error| format!("子 agent 查询失败: {error}"))?;
    let rows = stmt
        .query_map(params![session_id], map_agent_row)
        .map_err(|error| format!("子 agent 查询失败: {error}"))?;
    rows.map(|row| row.map_err(|error| format!("子 agent 行读取失败: {error}")))
        .collect()
}

/// 按 id 查单行（task_terminate 校验归属用）
pub fn get(db: &Db, id: &str) -> Option<AgentRow> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = conn
        .prepare(
            "SELECT id, origin_session, parent, kind, name, summary, status, outcome_summary, started_at, settled_at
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
        kind: row.get(3)?,
        name: row.get(4)?,
        summary: row.get(5)?,
        status: row.get(6)?,
        outcome_summary: row.get(7)?,
        started_at: row.get(8)?,
        settled_at: row.get(9)?,
    })
}

/// 启动恢复：残留 running → interrupted（执行随旧 daemon 已死）。返回恢复行数
pub fn recover_interrupted(db: &Db) -> usize {
    let conn = crate::repo::init::lock_db(db);
    let now = crate::util::now_iso();
    match conn.execute(
        "UPDATE agents SET status = 'interrupted', outcome_summary = 'daemon 重启',
                           settled_at = ?1, updated_at = ?1
         WHERE kind = 'sub' AND status = 'running'",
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
// 读取用 session_repo::tail_events / load_events / effective_messages。这里只管登记。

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
        let config = AgentConfig::default();
        insert_running(&db, "a1", "s1", "依赖调研", "调研依赖", &config, "10:00:00").unwrap();
        insert_running(&db, "a2", "s1", "", "整理文档", &config, "10:01:00").unwrap();
        insert_running(&db, "a3", "s2", "", "别的会话", &config, "10:02:00").unwrap();

        update_status(&db, "a1", "idle", "找到了 3 个候选库");

        let rows = list_by_session(&db, "s1").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "a2", "启动时间倒序");
        assert_eq!(rows[1].status, "idle");
        assert_eq!(rows[1].summary, "调研依赖");
        assert_eq!(rows[1].name, "依赖调研");
        assert_eq!(list_by_session(&db, "s2").unwrap().len(), 1);

        let one = get(&db, "a3").unwrap();
        assert_eq!(one.origin_session, "s2");
        assert!(get(&db, "nope").is_none());
    }

    #[test]
    fn recover_marks_running_interrupted() {
        let db = mem_db();
        let config = AgentConfig::default();
        insert_running(&db, "a1", "s1", "", "跑着", &config, "10:00:00").unwrap();
        insert_running(&db, "a2", "s1", "", "干完", &config, "10:00:30").unwrap();
        update_status(&db, "a2", "idle", "ok");

        assert_eq!(recover_interrupted(&db), 1);
        let rows = list_by_session(&db, "s1").unwrap();
        assert_eq!(
            rows.iter().find(|r| r.id == "a1").unwrap().status,
            "interrupted"
        );
        assert_eq!(rows.iter().find(|r| r.id == "a2").unwrap().status, "idle");
    }

    #[test]
    fn main_and_sub_store_current_config_in_same_registry() {
        let db = mem_db();
        let main_config = AgentConfig {
            model: "main-model".into(),
            ..Default::default()
        };
        let sub_config = AgentConfig {
            model: "sub-model".into(),
            ..Default::default()
        };
        insert_main(&db, "main-s1", "s1", &main_config).unwrap();
        insert_running(&db, "sub-1", "s1", "sub", "任务", &sub_config, "10:00:00").unwrap();

        assert_eq!(get_config(&db, "main-s1").unwrap().model, "main-model");
        assert_eq!(get_config(&db, "sub-1").unwrap().model, "sub-model");
    }

    #[test]
    fn release_keeps_agent_history_as_archive() {
        let db = mem_db();
        insert_running(
            &db,
            "a1",
            "s1",
            "",
            "调查依赖",
            &AgentConfig::default(),
            "10:00:00",
        )
        .unwrap();

        crate::agent::sessions::agent_message_log::AgentMessageLog::new(
            "a1".into(),
            Some(db.clone()),
        )
        .append(&wem_protocol::message::Message::user("调查过程"))
        .unwrap();

        release_agent(&db, "a1", "调查完成").unwrap();

        let row = get(&db, "a1").unwrap();
        assert_eq!(row.status, "released");
        assert_eq!(row.outcome_summary.as_deref(), Some("调查完成"));

        let messages =
            crate::repo::session_repo::tail_messages(&crate::repo::init::lock_db(&db), "a1", 10);
        assert_eq!(messages.len(), 1, "释放不能删除已有对话记录");
        assert_eq!(messages[0].kind, wem_protocol::message::MessageKind::User);
    }
}
