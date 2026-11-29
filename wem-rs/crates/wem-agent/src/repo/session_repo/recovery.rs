//! 崩溃恢复不变量
//!
//! 进程随时可能死在任意两步之间，所以「这两步必须一起成」的地方都住在这里：
//!
//! 1. 排队输入（agent_inputs）转成正式消息并销账。先写消息后销账会重投两次，
//!    先销账后写消息会丢输入，两者都只能是一笔事务；
//! 2. 孤儿会话（有消息、缺索引行）的登记行补齐——索引行只服务列表，重建它
//!    是幂等的 INSERT，读请求不依赖它是否已经补上。
//!
//! 队列因此只存「还没转正的事实」：入队与销账都不碰消息历史。

use rusqlite::{Connection, params};

use crate::agent::ledger::{InputCommand, LedgerMessage};

use super::append::append_in_transaction;

// ─── 登记行（列表索引）──────────────────────────────────────────

/// 建会话索引行：缺行才建（ON CONFLICT DO NOTHING），已有行一个字节都不动。
///
/// 自我幂等，调用方不需要先查 exists——首条用户消息（append.rs）与孤儿会话
/// 恢复（SessionRegistry::load_session）都直接调用它。
///
/// 这是 sessions.folder 唯一的建行处：folder 只在建行那一刻从 Agent 配置推
/// 一次（推法只有 Session::derive_folder 一处）。写进 sessions 之后那一行就是
/// 权威——同一会话的归属在建会话时定下，配置后来改了也不回填。
///
/// 配置读不出来与「登记行不存在」必须分开：前者按默认配置建行会把会话静默归成
/// 全局会话（folder 为空），后者才是真的没有配置可推。
pub fn materialize(
    conn: &Connection,
    agent_id: &str,
    session_id: &str,
    now: &str,
) -> Result<(), rusqlite::Error> {
    // 读坏就上抛（?）；缺行才是「没有配置可推」，按默认配置建行（归属为空即全局会话）
    let config = crate::repo::agent_repo::read_config_conn(conn, agent_id)?.unwrap_or_default();
    let folder = crate::agent::sessions::session::Session::derive_folder(&config);
    conn.execute(
        "INSERT INTO sessions (id, folder, title, message_count, created_at, updated_at)
         VALUES (?1, ?2, '', 0, ?3, ?3)
         ON CONFLICT(id) DO NOTHING",
        params![session_id, folder.as_deref().unwrap_or(""), now],
    )?;
    Ok(())
}

// ─── 排队输入（转正前的暂存）───────────────────────────────────

/// 待处理输入进入/离开队列。队列是辅助存储，不写入消息历史。
pub(crate) fn write_input(
    conn: &Connection,
    agent_id: &str,
    command: &InputCommand,
    now: &str,
) -> Result<(), rusqlite::Error> {
    match command {
        InputCommand::Enqueue {
            id,
            delivery,
            message,
        } => {
            let delivery = serde_json::to_string(delivery).unwrap_or_default();
            let message = serde_json::to_string(message).unwrap_or_else(|_| "{}".into());
            conn.execute(
                "INSERT INTO agent_inputs (id, agent_id, delivery, message, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                    agent_id = excluded.agent_id,
                    delivery = excluded.delivery,
                    message = excluded.message",
                params![id, agent_id, delivery, message, now],
            )?;
        }
        InputCommand::Claim { ids } => {
            for id in ids {
                conn.execute("DELETE FROM agent_inputs WHERE id = ?1", [id])?;
            }
        }
    }
    Ok(())
}

/// 把未消费输入原样转成正式消息并销账：读账本、追加消息、更新会话索引和
/// 删除账本行在同一个 SQLite 事务里完成。并发装载或中途崩溃都不会重投两次。
pub fn claim_pending_queued_inputs(
    conn: &Connection,
    agent_id: &str,
    session_id: &str,
    now: &str,
) -> Result<Vec<LedgerMessage>, String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let pending = {
        let mut stmt = tx
            .prepare(
                "SELECT id, message FROM agent_inputs
                  WHERE agent_id = ?1 ORDER BY rowid",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![agent_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows.into_iter()
            .map(|(id, payload)| -> Result<(String, LedgerMessage), String> {
                let message = serde_json::from_str::<LedgerMessage>(&payload)
                    .map_err(|e| format!("解析排队输入 {id} 失败: {e}"))?;
                Ok((id, message))
            })
            .collect::<Result<Vec<_>, String>>()?
    };
    if pending.is_empty() {
        return Ok(Vec::new());
    }

    // 转正与常规追加走同一条路径：seq 分配、首条物化、标题派生与索引计数
    // （is_history_visible 才 +1）都由 append_in_transaction 保证。不在此手抄
    // 一份 INSERT——两份 SQL 的计数规则迟早漂移
    for (_, message) in &pending {
        append_in_transaction(&tx, agent_id, Some(session_id), message, now)
            .map_err(|e| e.to_string())?;
    }

    for (id, _) in &pending {
        tx.execute("DELETE FROM agent_inputs WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(pending.into_iter().map(|(_, message)| message).collect())
}

#[cfg(test)]
mod tests {
    use super::super::{effective_messages, load_messages};
    use super::*;
    use wem_protocol::wire::agent::config::AgentConfig;

    /// 未消费的排队输入（按入队序）——测试对账用；生产读取走
    /// claim_pending_queued_inputs 的事务内查询。
    fn pending_queued_inputs(conn: &Connection, agent_id: &str) -> Vec<(String, LedgerMessage)> {
        let mut stmt = conn
            .prepare("SELECT id, message FROM agent_inputs WHERE agent_id = ?1 ORDER BY rowid")
            .expect("agent_inputs 可读");
        let rows = stmt
            .query_map(params![agent_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("agent_inputs 可查");
        rows.flatten()
            .filter_map(|(id, message)| {
                serde_json::from_str::<LedgerMessage>(&message)
                    .ok()
                    .map(|message| (id, message))
            })
            .collect()
    }

    /// 排队输入对账：queued 未销账按序返回、claimed 销账后清空——
    /// 崩溃恢复重投的依据（02 末节）
    #[test]
    fn pending_queued_inputs_reconciles() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let queued = |id: &str, text: &str| InputCommand::Enqueue {
            id: id.into(),
            delivery: wem_protocol::wire::agent::run::DeliveryMode::FollowUp,
            message: LedgerMessage::user(text),
        };
        write_input(&conn, "s1", &queued("q1", "hello"), "t").unwrap();
        write_input(&conn, "s1", &queued("q2", "world"), "t").unwrap();
        assert!(
            load_messages(&conn, "s1").unwrap().is_empty(),
            "待处理输入属于输入账本，不属于消息历史"
        );

        let pending = pending_queued_inputs(&conn, "s1");
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].0, "q1", "按入队序");
        assert_eq!(pending[0].1.text_content(), Some("hello"));

        // q1 被消费（销账）→ 只剩 q2
        write_input(
            &conn,
            "s1",
            &InputCommand::Claim {
                ids: vec!["q1".into()],
            },
            "t",
        )
        .unwrap();
        let pending = pending_queued_inputs(&conn, "s1");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, "q2");
        assert!(load_messages(&conn, "s1").unwrap().is_empty());
    }

    /// 原子转正：第二次 claim 不再返回同一批输入，消息表也只写一份。
    #[test]
    fn claim_pending_inputs_is_idempotent_across_crashes() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for (id, text) in [("q1", "hello"), ("q2", "world")] {
            write_input(
                &conn,
                "s1",
                &InputCommand::Enqueue {
                    id: id.into(),
                    delivery: wem_protocol::wire::agent::run::DeliveryMode::FollowUp,
                    message: LedgerMessage::user(text),
                },
                "t",
            )
            .unwrap();
        }

        let first = claim_pending_queued_inputs(&conn, "s1", "s1", "t2").unwrap();
        let second = claim_pending_queued_inputs(&conn, "s1", "s1", "t3").unwrap();
        assert_eq!(first.len(), 2);
        assert!(second.is_empty());
        assert_eq!(effective_messages(&conn, "s1").unwrap().len(), 2);
        assert!(pending_queued_inputs(&conn, "s1").is_empty());
    }

    /// 物化从 Agent 当前配置读取 folder。
    #[test]
    fn materialize_reads_folder_and_config_from_agent_state() {
        let db = crate::repo::init_memory_db();
        let cfg = AgentConfig {
            model: "m1".into(),
            working_dir: "L:\\proj".into(),
            ..Default::default()
        };
        crate::repo::agent_repo::insert_main(&db, "room-1", "room-1", &cfg).unwrap();
        let conn = crate::repo::init::lock_db(&db);
        materialize(&conn, "room-1", "room-1", "t1").unwrap();
        let ws: String = conn
            .query_row(
                "SELECT folder FROM sessions WHERE id = ?1",
                params!["room-1"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ws, "L:\\proj", "物化的 folder 来自 Agent 当前配置");

        let cfg2 = crate::repo::agent_repo::get_config_conn(&conn, "room-1").unwrap();
        assert_eq!(cfg2.model, "m1");
    }

    /// 物化自身幂等：重复调用不撞 sessions 的 UNIQUE(id)，也不改写已有的行。
    /// 建行处不止一个调用方（首条用户消息 / 孤儿恢复），谁先到都算数
    #[test]
    fn materialize_is_idempotent_and_the_row_stays_authoritative() {
        let db = crate::repo::init_memory_db();
        let cfg = AgentConfig {
            model: "m1".into(),
            working_dir: "L:\\proj".into(),
            ..Default::default()
        };
        crate::repo::agent_repo::insert_main(&db, "room-1", "room-1", &cfg).unwrap();
        {
            let conn = crate::repo::init::lock_db(&db);
            materialize(&conn, "room-1", "room-1", "t1").unwrap();
            materialize(&conn, "room-1", "room-1", "t2").unwrap();
            assert_eq!(
                session_row(&conn, "room-1"),
                ("L:\\proj".to_string(), "t1".to_string()),
                "重复物化不撞 UNIQUE，也不改写已有行"
            );
        }

        // 配置换了工作目录之后再物化：sessions.folder 是权威，不回填
        let moved = AgentConfig {
            working_dir: "L:\\other".into(),
            ..cfg
        };
        crate::repo::agent_repo::set_config(&db, "room-1", &moved).unwrap();
        let conn = crate::repo::init::lock_db(&db);
        materialize(&conn, "room-1", "room-1", "t3").unwrap();
        assert_eq!(
            session_row(&conn, "room-1"),
            ("L:\\proj".to_string(), "t1".to_string()),
            "归属在建会话时定下，配置改了也不回填"
        );
    }

    /// 索引行的 folder 与创建时刻——物化幂等用例的对账口径。
    fn session_row(conn: &Connection, session_id: &str) -> (String, String) {
        conn.query_row(
            "SELECT folder, created_at FROM sessions WHERE id = ?1",
            [session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("sessions 行可读")
    }
}
