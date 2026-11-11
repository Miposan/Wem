//! AgentEventLog — 一个 Agent 的 append-only 行为日志。

use wem_protocol::message::Message;
use wem_protocol::session::AgentConfig;

use super::events::HistoryEvent;
use crate::repo::Db;

#[derive(Clone)]
pub struct AgentEventLog {
    agent_id: String,
    session_id: Option<String>,
    db: Option<Db>,
}

impl AgentEventLog {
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

    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    pub fn append(&self, event: &HistoryEvent) -> Result<i64, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(-1);
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::append(
            &conn,
            &self.agent_id,
            self.session_id.as_deref(),
            event,
            &crate::util::now_iso(),
        )
        .map_err(|e| e.to_string())
    }

    pub fn derive_messages(&self) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::derive_messages(&conn, &self.agent_id).map_err(|e| e.to_string())
    }

    pub fn derive_messages_up_to(&self, up_to_seq: i64) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::derive_messages_up_to(&conn, &self.agent_id, up_to_seq)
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

    pub fn rewind_candidate(
        &self,
        point_id: &str,
    ) -> Result<Option<crate::repo::session_repo::RewindCandidate>, String> {
        Ok(self
            .rewind_candidates()?
            .into_iter()
            .find(|candidate| candidate.point.id == point_id))
    }

    pub fn last_definition(&self) -> Result<Option<(Option<String>, AgentConfig)>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(None);
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::last_definition(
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

    pub fn tail(&self, n: usize) -> Result<Vec<HistoryEvent>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::tail_events(
            &conn,
            &self.agent_id,
            n,
        ))
    }

    pub fn messages(&self, offset: usize, limit: usize) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::messages(
            &conn,
            &self.agent_id,
            offset as i64,
            limit as i64,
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

    pub fn materialize_session_index(&self, session_id: &str) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        if !crate::repo::session_repo::exists(&conn, session_id).map_err(|e| e.to_string())? {
            crate::repo::session_repo::materialize(
                &conn,
                &self.agent_id,
                session_id,
                &crate::util::now_iso(),
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
