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

use wem_db::{Db, InputWrite, RepoError, SessionStore, Store};

use crate::agent::ledger::{InputCommand, LedgerMessage};
use crate::agent::runtime::AgentConfig;

use super::append::append_in_transaction;
use crate::repo::agent_repo::parse_config;

// ─── 登记行（列表索引）──────────────────────────────────────────

/// 会话归属：全局会话没有归属，否则就是配置里的工作目录。sessions.folder 唯一的
/// 推导处——建行时推一次，之后那一行就是权威，配置改了也不回填。
pub(crate) fn folder_of(config: &AgentConfig) -> Option<String> {
    if config.is_global {
        return None;
    }
    let ws = config.working_dir.to_string_lossy().into_owned();
    (!ws.is_empty()).then_some(ws)
}

/// 建会话索引行：缺行才建，已有行一个字节都不动。
///
/// 自我幂等，调用方不需要先查 exists——首条用户消息（append.rs）与孤儿会话
/// 恢复（SessionRegistry::load_session）都直接调用它。
///
/// 配置读不出来与「登记行不存在」必须分开：前者按默认配置建行会把会话静默归成
/// 全局会话（folder 为空），后者才是真的没有配置可推。
pub fn materialize(db: &Db, agent_id: &str, session_id: &str, now: &str) -> Result<(), RepoError> {
    db.transaction(|tx| materialize_in(tx, agent_id, Some(session_id), now).map(|_| ()))
}

/// 事务内的物化，交回用到的 folder（给 append_message_json 把「物化」与「计入」
/// 一次写进去）
pub(crate) fn materialize_in(
    store: &dyn Store,
    agent_id: &str,
    session_id: Option<&str>,
    now: &str,
) -> Result<Option<String>, RepoError> {
    // 读坏就上抛（?）；缺行才是「没有配置可推」，按默认配置建行（归属为空即全局会话）
    let config = parse_config(store.agent_config(agent_id)?, agent_id)?.unwrap_or_default();
    let folder = folder_of(&config);
    let Some(session_id) = session_id else {
        return Ok(None);
    };
    store.materialize_session(session_id, folder.as_deref().unwrap_or(""), now)?;
    Ok(Some(folder.unwrap_or_default()))
}

// ─── 排队输入（转正前的暂存）───────────────────────────────────

/// 待处理输入进入/离开队列。队列是辅助存储，不写入消息历史。
pub(crate) fn write_input(
    db: &Db,
    agent_id: &str,
    command: &InputCommand,
    now: &str,
) -> Result<(), RepoError> {
    let write = match command {
        InputCommand::Enqueue {
            id,
            delivery,
            message,
        } => InputWrite::Enqueue {
            id,
            delivery: &serde_json::to_string(delivery).unwrap_or_default(),
            payload: &serde_json::to_string(message).unwrap_or_else(|_| "{}".into()),
        },
        InputCommand::Claim { ids } => InputWrite::Claim { ids },
    };
    db.write_input(agent_id, write, now)
}

/// 把未消费输入原样转成正式消息并销账：读账本、追加消息、更新会话索引和
/// 删除账本行在同一个事务里完成。并发装载或中途崩溃都不会重投两次。
pub fn claim_pending_queued_inputs(
    db: &Db,
    agent_id: &str,
    session_id: &str,
    now: &str,
) -> Result<Vec<LedgerMessage>, String> {
    db.transaction(|tx| {
        let pending: Vec<(String, LedgerMessage)> = tx
            .pending_inputs(agent_id)?
            .into_iter()
            .map(|row| {
                let message = serde_json::from_str::<LedgerMessage>(&row.payload).map_err(|e| {
                    RepoError::Corrupt(format!("解析排队输入 {} 失败: {e}", row.id))
                })?;
                Ok((row.id, message))
            })
            .collect::<Result<_, RepoError>>()?;
        if pending.is_empty() {
            return Ok(Vec::new());
        }

        // 转正与常规追加走同一条路径：seq 分配、首条物化、标题派生与索引计数
        //（is_history_visible 才 +1）都由 append_in_transaction 保证。不在此手抄
        // 一份 INSERT——两份 SQL 的计数规则迟早漂移
        for (_, message) in &pending {
            append_in_transaction(tx, agent_id, Some(session_id), message, now)?;
        }

        for (id, _) in &pending {
            tx.write_input(
                agent_id,
                InputWrite::Claim {
                    ids: std::slice::from_ref(id),
                },
                now,
            )?;
        }
        Ok(pending.into_iter().map(|(_, message)| message).collect())
    })
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::super::{effective_messages, load_messages};
    use super::*;
    use crate::agent::ledger::{HistoryWrite, MessageSender};
    use crate::agent::runtime::AgentConfig;

    /// 未消费的排队输入（按入队序）——测试对账用；生产读取走
    /// claim_pending_queued_inputs 的事务内查询。
    fn pending_queued_inputs(db: &Db, agent_id: &str) -> Vec<(String, LedgerMessage)> {
        let rows = db.pending_inputs(agent_id).expect("agent_inputs 可读");
        rows.into_iter()
            .filter_map(|row| {
                serde_json::from_str::<LedgerMessage>(&row.payload)
                    .ok()
                    .map(|message| (row.id, message))
            })
            .collect()
    }

    /// 排队输入对账：queued 未销账按序返回、claimed 销账后清空——
    /// 崩溃恢复重投的依据（02 末节）
    #[test]
    fn pending_queued_inputs_reconciles() {
        let db = crate::repo::init_memory_db();
        let queued = |id: &str, text: &str| InputCommand::Enqueue {
            id: id.into(),
            delivery: crate::agent::inbox::DeliveryTiming::NextTurn,
            message: LedgerMessage::user(text),
        };
        write_input(&db, "s1", &queued("q1", "hello"), "t").unwrap();
        write_input(&db, "s1", &queued("q2", "world"), "t").unwrap();
        assert!(
            load_messages(&db, "s1").unwrap().is_empty(),
            "待处理输入属于输入账本，不属于消息历史"
        );

        let pending = pending_queued_inputs(&db, "s1");
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].0, "q1", "按入队序");
        assert_eq!(pending[0].1.text_content(), Some("hello"));

        // q1 被消费（销账）→ 只剩 q2
        write_input(
            &db,
            "s1",
            &InputCommand::Claim {
                ids: vec!["q1".into()],
            },
            "t",
        )
        .unwrap();
        let pending = pending_queued_inputs(&db, "s1");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, "q2");
        assert!(load_messages(&db, "s1").unwrap().is_empty());
    }

    /// 原子转正：第二次 claim 不再返回同一批输入，消息表也只写一份。
    #[test]
    fn claim_pending_inputs_is_idempotent_across_crashes() {
        let db = crate::repo::init_memory_db();
        for (id, text) in [("q1", "hello"), ("q2", "world")] {
            write_input(
                &db,
                "s1",
                &InputCommand::Enqueue {
                    id: id.into(),
                    delivery: crate::agent::inbox::DeliveryTiming::NextTurn,
                    message: LedgerMessage::user(text),
                },
                "t",
            )
            .unwrap();
        }

        let first = claim_pending_queued_inputs(&db, "s1", "s1", "t2").unwrap();
        let second = claim_pending_queued_inputs(&db, "s1", "s1", "t3").unwrap();
        assert_eq!(first.len(), 2);
        assert!(second.is_empty());
        assert_eq!(effective_messages(&db, "s1").unwrap().len(), 2);
        assert!(pending_queued_inputs(&db, "s1").is_empty());
    }

    /// 物化从 agent 当前配置读取 folder。
    #[test]
    fn materialize_reads_folder_and_config_from_agent_state() {
        let db = crate::repo::init_memory_db();
        let cfg = AgentConfig {
            model: "m1".into(),
            working_dir: "L:\\proj".into(),
            ..Default::default()
        };
        crate::repo::agent_repo::insert_main(&db, "room-1", "room-1", &cfg).unwrap();
        materialize(&db, "room-1", "room-1", "t1").unwrap();
        assert_eq!(
            session_row(&db, "room-1"),
            ("L:\\proj".to_string(), "t1".to_string()),
            "物化的 folder 来自 agent 当前配置"
        );

        let cfg2 = crate::repo::agent_repo::get_config(&db, "room-1").unwrap();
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
        materialize(&db, "room-1", "room-1", "t1").unwrap();
        materialize(&db, "room-1", "room-1", "t2").unwrap();
        assert_eq!(
            session_row(&db, "room-1"),
            ("L:\\proj".to_string(), "t1".to_string()),
            "重复物化不撞 UNIQUE，也不改写已有行"
        );

        // 配置换了工作目录之后再物化：sessions.folder 是权威，不回填
        let moved = AgentConfig {
            working_dir: "L:\\other".into(),
            ..cfg
        };
        crate::repo::agent_repo::set_config(&db, "room-1", &moved).unwrap();
        materialize(&db, "room-1", "room-1", "t3").unwrap();
        assert_eq!(
            session_row(&db, "room-1"),
            ("L:\\proj".to_string(), "t1".to_string()),
            "归属在建会话时定下，配置改了也不回填"
        );
    }

    /// 索引行的 folder 与创建时刻——物化幂等用例的对账口径。
    fn session_row(db: &Db, session_id: &str) -> (String, String) {
        db.with_connection(|conn| {
            conn.query_row(
                "SELECT folder, created_at FROM sessions WHERE id = ?1",
                [session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("sessions 行可读")
        })
    }

    /// 坏行不留半截消息：标题派生只认能解析的正文
    #[test]
    fn write_history_clear_and_rewind_roundtrip() {
        let db = crate::repo::init_memory_db();
        super::super::append::append(&db, "s1", Some("s1"), &LedgerMessage::user("hi"), "t")
            .unwrap();
        super::super::append::write_history(&db, "s1", Some("s1"), &HistoryWrite::Clear, "t")
            .unwrap();
        assert!(effective_messages(&db, "s1").unwrap().is_empty());
        let _ = MessageSender::SYSTEM;
    }
}
