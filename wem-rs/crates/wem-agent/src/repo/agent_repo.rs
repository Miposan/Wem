//! 子 agent 登记的领域侧：出生事务（登记行与初始对话同一事务落库）、状态随生命
//! 周期迁移、释放删除、重启恢复把残留 running 标 interrupted。与 background_tasks
//!（哑进程）解耦。SQL 在 wem-db 的 AgentStore；这里只管 AgentConfig 的序列化与
//! 事务的编排。

use wem_db::{AgentStore, Db, NewAgent, RepoError};

use crate::agent::ledger::LedgerMessage;
use crate::agent::runtime::AgentConfig;

/// 主 agent 的持久键前缀。会话内逻辑 id 仍是 main。
pub(crate) const MAIN_AGENT_KEY_PREFIX: &str = "main-";

/// 会话 id 对应的主 agent 持久键。一个库里多个会话的主 agent 各占一行，
/// 逻辑 id（main）不够用。
pub(crate) fn main_agent_key(session_id: &str) -> String {
    format!("{MAIN_AGENT_KEY_PREFIX}{session_id}")
}

/// 登记行（读出形态）
pub(crate) use wem_db::AgentRow;

// ─── 登记 ──────────────────────────────────────────────────────

pub(crate) struct SubAgentStart<'a> {
    pub id: &'a str,
    pub origin_session: &'a str,
    pub name: &'a str,
    pub summary: &'a str,
    pub config: &'a AgentConfig,
    pub initial_messages: &'a [LedgerMessage],
    pub started_at: &'a str,
}

/// 原子地登记子 agent 并写入它的初始对话。调用方在事务成功后才把实体
/// 放入内存成员表，因此失败不会留下只有登记行或只有日志的半出生状态。
pub(crate) fn start_sub_agent(db: &Db, start: SubAgentStart<'_>) -> Result<(), String> {
    let config = serde_json::to_string(start.config).map_err(|error| error.to_string())?;
    let parent = main_agent_key(start.origin_session);
    let messages: Vec<(String, String, bool)> = start
        .initial_messages
        .iter()
        .map(|message| {
            (
                message.kind().to_string(),
                serde_json::to_string(message).unwrap_or_else(|_| "{}".into()),
                message.kind().is_history_visible(),
            )
        })
        .collect();
    db.transaction(|tx| {
        tx.upsert_sub_agent(
            NewAgent {
                id: start.id,
                origin_session: start.origin_session,
                parent: &parent,
                name: start.name,
                summary: start.summary,
                config: &config,
            },
            start.started_at,
        )?;
        for (kind, payload, counted) in &messages {
            crate::repo::session_repo::append_message_json(
                tx,
                start.id,
                None,
                kind,
                payload,
                *counted,
                start.started_at,
            )?;
        }
        Ok(())
    })
    .map_err(|error| format!("子 agent 出生事务失败: {error}"))
}

pub(crate) fn insert_main(
    db: &Db,
    id: &str,
    session_id: &str,
    config: &AgentConfig,
) -> Result<(), String> {
    let config = serde_json::to_string(config).map_err(|e| e.to_string())?;
    db.upsert_main_agent(id, session_id, &config, &crate::time::now_iso())
        .map_err(|e| e.to_string())
}

pub(crate) fn set_config(db: &Db, id: &str, config: &AgentConfig) -> Result<(), String> {
    let config = serde_json::to_string(config).map_err(|e| e.to_string())?;
    let changed = db
        .set_agent_config(id, &config, &crate::time::now_iso())
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err(format!("Agent {id} 不在当前状态表"));
    }
    Ok(())
}

pub(crate) fn get_config(db: &Db, id: &str) -> Option<AgentConfig> {
    read_config(db, id).ok().flatten()
}

/// 读 agent 登记配置：「没有这一行」与「行在但读不出来」是两件事。
/// Ok(None) = 没有登记行，调用方按默认配置继续；Err = 行在，SQL 失败或
/// payload 解析失败——此时按默认配置继续会把 agent 静默当成出厂状态
/// （例如把会话归属算成「无归属」）。
pub(crate) fn read_config(db: &Db, id: &str) -> Result<Option<AgentConfig>, RepoError> {
    parse_config(db.agent_config(id)?, id)
}

pub(crate) fn parse_config(
    payload: Option<String>,
    id: &str,
) -> Result<Option<AgentConfig>, RepoError> {
    payload
        .map(|json| {
            serde_json::from_str(&json).map_err(|error| {
                RepoError::Corrupt(format!("agent {id} 的登记配置解析失败: {error}"))
            })
        })
        .transpose()
}

pub(crate) fn exists(db: &Db, id: &str) -> bool {
    db.agent_exists(id).unwrap_or(false)
}

/// 更新运行态（idle / hibernated / running 等；池语义下状态是持续的，非终态）。
/// outcome_summary 记最近一轮的结果尾部
pub(crate) fn update_status(db: &Db, id: &str, status: &str, outcome_summary: &str) {
    if let Err(error) = update_status_checked(db, id, status, outcome_summary) {
        tracing::warn!("子 agent 状态更新失败: {error}");
    }
}

/// 更新任务摘要和运行态。子 agent 在收到新一轮任务时使用。
pub(crate) fn update_summary_and_status(
    db: &Db,
    id: &str,
    status: &str,
    summary: &str,
    outcome_summary: &str,
) {
    if let Err(error) = db.update_agent_summary(
        id,
        status,
        summary,
        outcome_summary,
        &crate::time::now_iso(),
    ) {
        tracing::warn!("子 agent 任务摘要更新失败: {error}");
    }
}

/// 与 update_status 相同的单行状态迁移，但把错误交回事务调用方。
/// 启动/投递回滚需要知道持久状态是否真的退回。
pub(crate) fn update_status_checked(
    db: &Db,
    id: &str,
    status: &str,
    outcome_summary: &str,
) -> Result<(), String> {
    db.update_agent_status(id, status, outcome_summary, &crate::time::now_iso())
        .map_err(|e| format!("子 agent 状态更新失败: {e}"))
}

/// 释放子 agent：只更新当前状态，不写消息历史。日志保留为归档。
pub(crate) fn release_agent(db: &Db, id: &str, summary: &str) -> Result<(), String> {
    db.release_agent(id, summary, &crate::time::now_iso())
        .map_err(|e| format!("释放子 agent 失败: {e}"))
}

/// 按会话查登记行（成员恢复与任务投影用），启动时间倒序
pub(crate) fn list_by_session(db: &Db, session_id: &str) -> Result<Vec<AgentRow>, String> {
    db.agents_in_session(session_id)
        .map_err(|error| format!("子 agent 查询失败: {error}"))
}

/// 启动恢复：残留 running → interrupted（执行随旧 daemon 已死）。返回恢复行数
pub fn recover_interrupted(db: &Db) -> usize {
    match db.recover_interrupted_agents(&crate::time::now_iso()) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("子 agent 恢复标记失败: {e}");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试辅助：出生登记一行 running 子 agent（无初始对话）
    fn start_sub(
        db: &Db,
        id: &str,
        session: &str,
        name: &str,
        summary: &str,
        config: &AgentConfig,
        started_at: &str,
    ) {
        start_sub_agent(
            db,
            SubAgentStart {
                id,
                origin_session: session,
                name,
                summary,
                config,
                initial_messages: &[],
                started_at,
            },
        )
        .unwrap();
    }

    #[test]
    fn insert_settle_list_roundtrip() {
        let db = crate::repo::init_memory_db();
        let config = AgentConfig::default();
        start_sub(&db, "a1", "s1", "依赖调研", "调研依赖", &config, "10:00:00");
        start_sub(&db, "a2", "s1", "", "整理文档", &config, "10:01:00");
        start_sub(&db, "a3", "s2", "", "别的会话", &config, "10:02:00");

        update_status(&db, "a1", "idle", "找到了 3 个候选库");

        let rows = list_by_session(&db, "s1").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "a2", "启动时间倒序");
        assert_eq!(rows[1].status, "idle");
        assert_eq!(rows[1].summary, "调研依赖");
        assert_eq!(rows[1].name, "依赖调研");
        assert_eq!(list_by_session(&db, "s2").unwrap().len(), 1);
    }

    #[test]
    fn recover_marks_running_interrupted() {
        let db = crate::repo::init_memory_db();
        let config = AgentConfig::default();
        start_sub(&db, "a1", "s1", "", "跑着", &config, "10:00:00");
        start_sub(&db, "a2", "s1", "", "干完", &config, "10:00:30");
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
        let db = crate::repo::init_memory_db();
        let main_config = AgentConfig {
            model: "main-model".into(),
            ..Default::default()
        };
        let sub_config = AgentConfig {
            model: "sub-model".into(),
            ..Default::default()
        };
        insert_main(&db, "main-s1", "s1", &main_config).unwrap();
        start_sub(&db, "sub-1", "s1", "sub", "任务", &sub_config, "10:00:00");

        assert_eq!(get_config(&db, "main-s1").unwrap().model, "main-model");
        assert_eq!(get_config(&db, "sub-1").unwrap().model, "sub-model");
    }

    #[test]
    fn release_keeps_agent_history_as_archive() {
        let db = crate::repo::init_memory_db();
        start_sub(
            &db,
            "a1",
            "s1",
            "",
            "调查依赖",
            &AgentConfig::default(),
            "10:00:00",
        );

        crate::agent::sessions::agent_message_log::AgentMessageLog::new(
            "a1".into(),
            Some(db.clone()),
        )
        .append(&crate::agent::ledger::LedgerMessage::user("调查过程"))
        .unwrap();

        release_agent(&db, "a1", "调查完成").unwrap();

        let row = list_by_session(&db, "s1")
            .unwrap()
            .into_iter()
            .find(|row| row.id == "a1")
            .unwrap();
        assert_eq!(row.status, "released");
        assert_eq!(row.outcome_summary.as_deref(), Some("调查完成"));

        let messages: Vec<crate::agent::ledger::LedgerMessage> =
            crate::repo::session_repo::load_messages(&db, "a1")
                .unwrap()
                .into_iter()
                .map(|row| row.message)
                .collect();
        assert_eq!(messages.len(), 1, "释放不能删除已有对话记录");
        assert_eq!(messages[0].kind(), crate::agent::ledger::MessageKind::User);
    }
}
