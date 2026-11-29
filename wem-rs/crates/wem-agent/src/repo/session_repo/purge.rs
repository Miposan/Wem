//! 会话销毁不变量
//!
//! 表之间没有外键约束（见 repo/schema.rs 的「外键与级联」一节），一次会话
//! 销毁横跨 agent_messages / agent_history_ops / agent_inputs / agents /
//! background_tasks / sessions，删漏一张就留下读不到的孤儿行。所以删净事实面
//! 必须是一笔事务：要么全在要么全不在，上层只在事务成功后才清文件目录。

use rusqlite::Connection;

/// 一张要清空的表凭什么归到会话上。
enum SessionFactOwner {
    /// 按 agent 归属：调用方给的 agent 列表 + 库里登记着本会话的子 agent
    Agents,
    /// 会话自己的一行，按给定列名定位（列名是本模块的常量，拼进 SQL 没有注入面）
    Session(&'static str),
}

struct SessionFactTable {
    table: &'static str,
    owner: SessionFactOwner,
}

/// 会话事实面的全部表，顺序即执行顺序。
///
/// 顺序不是装饰：按 agent 归属的三张表要先删，子 agent 的 id 只从 agents 表查
/// 得到，agents 删早了那些子 agent 的消息就成了读不到的孤儿行；sessions 索引行
/// 是「会话还在」的判据，最后删。加表只改这里——用例按同一份清单逐张断言无残留。
const SESSION_FACT_TABLES: &[SessionFactTable] = &[
    SessionFactTable {
        table: "agent_messages",
        owner: SessionFactOwner::Agents,
    },
    SessionFactTable {
        table: "agent_history_ops",
        owner: SessionFactOwner::Agents,
    },
    SessionFactTable {
        table: "agent_inputs",
        owner: SessionFactOwner::Agents,
    },
    SessionFactTable {
        table: "agents",
        owner: SessionFactOwner::Session("origin_session"),
    },
    SessionFactTable {
        table: "background_tasks",
        owner: SessionFactOwner::Session("origin_session"),
    },
    SessionFactTable {
        table: "sessions",
        owner: SessionFactOwner::Session("id"),
    },
];

/// 会话销毁的事实面一次删除。文件目录由上层在事务成功后再清理。
pub fn delete_session_facts(
    conn: &Connection,
    session_id: &str,
    agent_ids: &[String],
) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    for fact in SESSION_FACT_TABLES {
        match &fact.owner {
            SessionFactOwner::Agents => {
                // 两段都要：内存里已知的成员（可能已从 agents 表释放）按 id 清，
                // 库里登记着归属本会话的子 agent 走子查询
                for agent_id in agent_ids {
                    tx.execute(
                        &format!("DELETE FROM {} WHERE agent_id = ?1", fact.table),
                        [agent_id],
                    )?;
                }
                tx.execute(
                    &format!(
                        "DELETE FROM {} WHERE agent_id IN
                          (SELECT id FROM agents WHERE origin_session = ?1)",
                        fact.table
                    ),
                    [session_id],
                )?;
            }
            SessionFactOwner::Session(column) => {
                tx.execute(
                    &format!("DELETE FROM {} WHERE {} = ?1", fact.table, column),
                    [session_id],
                )?;
            }
        }
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ledger::LedgerMessage;
    use crate::agent::ledger::{HistoryWrite, InputCommand};
    use crate::repo::agent_repo::SubAgentStart;
    use wem_protocol::wire::agent::config::AgentConfig;
    use wem_protocol::wire::agent::run::DeliveryMode;

    /// 六张表一次删净：造出会话（主 agent + 子 agent）的全部事实，删完按同一份
    /// 表清单逐张断言无残留；别的会话一行都不能少。
    #[test]
    fn delete_session_facts_leaves_no_row_of_the_session() {
        let db = crate::repo::init_memory_db();
        let config = AgentConfig::default();
        crate::repo::agent_repo::insert_main(&db, "room-1", "room-1", &config).unwrap();
        // 子 agent 的初始对话由出生事务写进 agent_messages（agent_id = sub-1），
        // 它的 id 不进调用方的列表——只能靠 agents.origin_session 找到
        crate::repo::agent_repo::start_sub_agent(
            &db,
            SubAgentStart {
                id: "sub-1",
                origin_session: "room-1",
                name: "helper",
                summary: "干活",
                config: &config,
                initial_messages: &[LedgerMessage::user("sub hello")],
                started_at: "t",
            },
        )
        .unwrap();
        crate::repo::background_repo::insert_running(
            &db, "bg-1", "room-1", "room-1", "sleep 1", "t",
        );
        {
            let conn = crate::repo::init::lock_db(&db);
            for (agent_id, session_id, text) in [
                ("room-1", "room-1", "hi"),
                ("room-1", "room-1", "again"),
                // 邻居会话：删 room-1 时一条都不能少
                ("room-2", "room-2", "keep me"),
            ] {
                crate::repo::session_repo::append(
                    &conn,
                    agent_id,
                    Some(session_id),
                    &LedgerMessage::user(text),
                    "t",
                )
                .unwrap();
            }
            crate::repo::session_repo::write_history(
                &conn,
                "room-1",
                Some("room-1"),
                &HistoryWrite::Clear,
                "t",
            )
            .unwrap();
            crate::repo::session_repo::write_input(
                &conn,
                "room-1",
                &InputCommand::Enqueue {
                    id: "q1".into(),
                    delivery: DeliveryMode::FollowUp,
                    message: LedgerMessage::user("queued"),
                },
                "t",
            )
            .unwrap();
        }

        let conn = crate::repo::init::lock_db(&db);
        assert!(
            row_counts(&conn).iter().all(|(_, count)| *count > 0),
            "测试前提：六张表都要先有本会话的行: {:?}",
            row_counts(&conn)
        );
        delete_session_facts(&conn, "room-1", &["room-1".to_string()]).unwrap();
        let expected: Vec<(&str, i64)> = SESSION_FACT_TABLES
            .iter()
            .map(|fact| (fact.table, 0))
            .collect();
        assert_eq!(row_counts(&conn), expected, "会话的六张表一张都不许留行");

        // 邻居会话不受影响
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM agent_messages WHERE agent_id = 'room-2'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .expect("COUNT 查询不会失败"),
            1,
            "别的会话的消息不能被连带删掉"
        );
        assert!(
            crate::repo::session_repo::exists(&conn, "room-2").unwrap(),
            "别的会话的索引行不能被连带删掉"
        );
    }

    /// 按 SESSION_FACT_TABLES 数本会话（room-1 + 子 agent sub-1）的残留行。
    fn row_counts(conn: &Connection) -> Vec<(&'static str, i64)> {
        SESSION_FACT_TABLES
            .iter()
            .map(|fact| {
                let sql = match &fact.owner {
                    SessionFactOwner::Agents => format!(
                        "SELECT (SELECT COUNT(*) FROM {table} WHERE agent_id = 'room-1')
                              + (SELECT COUNT(*) FROM {table} WHERE agent_id = 'sub-1')",
                        table = fact.table
                    ),
                    SessionFactOwner::Session(column) => format!(
                        "SELECT COUNT(*) FROM {table} WHERE {column} = 'room-1'",
                        table = fact.table
                    ),
                };
                let count = conn
                    .query_row(&sql, [], |row| row.get::<_, i64>(0))
                    .expect("COUNT 查询不会失败");
                (fact.table, count)
            })
            .collect()
    }
}
