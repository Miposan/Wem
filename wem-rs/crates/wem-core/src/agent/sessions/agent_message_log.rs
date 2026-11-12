//! AgentMessageLog — 一个 Agent 的 append-only Message 历史门面。

use wem_protocol::message::Message;
use wem_protocol::session::AgentHistoryPage;

use super::history::{HistoryActionRow, HistoryWrite};
use super::input_commands::InputCommand;
use crate::agent::message_index::MessageIndex;
use crate::repo::Db;

/// 一份完整消息历史和由它派生的索引。
#[derive(Debug, Clone)]
pub struct MessageHistory {
    pub messages: Vec<Message>,
    pub index: MessageIndex,
    pub actions: Vec<HistoryActionRow>,
}

#[derive(Clone)]
pub struct AgentMessageLog {
    agent_id: String,
    session_id: Option<String>,
    db: Option<Db>,
}

impl AgentMessageLog {
    pub fn new(agent_id: String, db: Option<Db>) -> Self {
        Self {
            agent_id,
            session_id: None,
            db,
        }
    }

    pub fn main(agent_id: String, session_id: String, db: Option<Db>) -> Self {
        Self {
            agent_id,
            session_id: Some(session_id),
            db,
        }
    }

    pub fn append(&self, message: &Message) -> Result<i64, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(-1);
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::append(
            &conn,
            &self.agent_id,
            self.session_id.as_deref(),
            message,
            &crate::util::now_iso(),
        )
        .map_err(|e| e.to_string())
    }

    pub fn write(&self, write: &HistoryWrite) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::write_history(
            &conn,
            &self.agent_id,
            self.session_id.as_deref(),
            write,
            &crate::util::now_iso(),
        )
        .map_err(|error| error.to_string())
    }

    /// 返回完整消息列表及派生索引。
    pub fn history(&self) -> Result<MessageHistory, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(MessageHistory {
                messages: Vec::new(),
                index: MessageIndex::default(),
                actions: Vec::new(),
            });
        };
        let conn = crate::repo::init::lock_db(db);
        let rows = crate::repo::session_repo::load_messages(&conn, &self.agent_id)
            .map_err(|error| error.to_string())?;
        let messages = rows.into_iter().map(|row| row.message).collect::<Vec<_>>();
        let index = MessageIndex::from_messages(&messages);
        let actions = crate::repo::session_repo::load_actions(&conn, &self.agent_id)
            .map_err(|error| error.to_string())?;
        Ok(MessageHistory {
            messages,
            index,
            actions,
        })
    }

    /// 按时间筛选消息，范围为左闭右开的 UTC Unix 毫秒区间。
    pub fn messages_between(&self, start_ms: i64, end_ms: i64) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::messages_between(&conn, &self.agent_id, start_ms, end_ms)
            .map_err(|error| error.to_string())
    }

    pub fn write_input(&self, command: &InputCommand) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::write_input(
            &conn,
            &self.agent_id,
            command,
            &crate::util::now_iso(),
        )
        .map_err(|e| e.to_string())
    }

    pub fn rewind_committed_after(&self, target_seq: i64, before_seq: i64) -> Result<bool, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(false);
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::rewind_committed_after(
            &conn,
            &self.agent_id,
            target_seq,
            before_seq,
        )
        .map_err(|e| e.to_string())
    }

    pub fn effective_messages(&self) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::effective_messages(&conn, &self.agent_id)
            .map_err(|e| e.to_string())
    }

    pub fn effective_messages_up_to(&self, up_to_seq: i64) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::effective_messages_up_to(&conn, &self.agent_id, up_to_seq)
            .map_err(|e| e.to_string())
    }

    pub fn max_seq(&self) -> Result<Option<i64>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(None);
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::max_seq(&conn, &self.agent_id))
    }

    pub fn rewind_target_visible(&self, target_seq: i64) -> Result<bool, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(false);
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::rewind_target_visible(
            &conn,
            &self.agent_id,
            target_seq,
        ))
    }

    pub fn rewind_candidates(
        &self,
    ) -> Result<Vec<crate::repo::session_repo::RewindCandidate>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::rewind_candidates(
            &conn,
            &self.agent_id,
        ))
    }

    pub fn pending_queued_inputs(&self) -> Result<Vec<(String, Message)>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::pending_queued_inputs(
            &conn,
            &self.agent_id,
        ))
    }

    /// 原子领取未消费输入：成功返回需要并入内存窗口的消息。
    pub fn claim_pending_queued_inputs(&self, session_id: &str) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::claim_pending_queued_inputs(
            &conn,
            &self.agent_id,
            session_id,
            &crate::util::now_iso(),
        )
    }

    pub fn tail(&self, n: usize) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::tail_messages(
            &conn,
            &self.agent_id,
            n,
        ))
    }

    pub fn display_messages(&self, offset: usize, limit: usize) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::display_messages(
            &conn,
            &self.agent_id,
            offset as i64,
            limit as i64,
        ))
    }

    pub fn history_page(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentHistoryPage, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(AgentHistoryPage {
                entries: Vec::new(),
                next_cursor: None,
            });
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::history_page(
            &conn,
            &self.agent_id,
            cursor,
            limit,
        ))
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::search_messages(
            &conn,
            &self.agent_id,
            query,
            limit as i64,
        ))
    }

    pub fn delete(&self) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::delete_agent_log(&conn, &self.agent_id)
            .map_err(|e| e.to_string())
    }
}
