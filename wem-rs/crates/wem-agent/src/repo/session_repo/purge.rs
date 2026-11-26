//! 会话销毁不变量
//!
//! 表之间没有外键约束（见 repo/schema.rs 的「外键与级联」一节），一次会话
//! 销毁横跨 agent_messages / agent_history_ops / agent_inputs / agents /
//! background_tasks / sessions，删漏一张就留下读不到的孤儿行。所以删净事实面
//! 必须是一笔事务：要么全在要么全不在，上层只在事务成功后才清文件目录。

use rusqlite::Connection;

/// 会话销毁的事实面一次删除。文件目录由上层在事务成功后再清理。
///
/// 表之间没有外键约束（见 repo/schema.rs 模块文档「外键与级联」），顺序与
/// 覆盖面全靠这里：漏一张表就留下孤儿行
pub fn delete_session_facts(
    conn: &Connection,
    session_id: &str,
    agent_ids: &[String],
) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    for agent_id in agent_ids {
        tx.execute("DELETE FROM agent_messages WHERE agent_id = ?1", [agent_id])?;
        tx.execute(
            "DELETE FROM agent_history_ops WHERE agent_id = ?1",
            [agent_id],
        )?;
        tx.execute("DELETE FROM agent_inputs WHERE agent_id = ?1", [agent_id])?;
    }
    tx.execute(
        "DELETE FROM agent_messages
          WHERE agent_id IN (SELECT id FROM agents WHERE origin_session = ?1)",
        [session_id],
    )?;
    tx.execute(
        "DELETE FROM agent_history_ops
          WHERE agent_id IN (SELECT id FROM agents WHERE origin_session = ?1)",
        [session_id],
    )?;
    tx.execute(
        "DELETE FROM agent_inputs
          WHERE agent_id IN (SELECT id FROM agents WHERE origin_session = ?1)",
        [session_id],
    )?;
    tx.execute("DELETE FROM agents WHERE origin_session = ?1", [session_id])?;
    tx.execute(
        "DELETE FROM background_tasks WHERE origin_session = ?1",
        [session_id],
    )?;
    tx.execute("DELETE FROM sessions WHERE id = ?1", [session_id])?;
    tx.commit()
}
