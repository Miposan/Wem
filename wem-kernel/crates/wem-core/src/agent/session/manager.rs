//! SessionManager — 活跃会话的生命周期管理（创建/查找/销毁/持久化/恢复）

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{broadcast, Mutex};
use tokio_util::sync::CancellationToken;

use crate::agent::provider::Message;
use crate::agent::session::event::AgentEvent;
use crate::agent::session::session::Session;
use crate::agent::session::types::{EventSender, SessionConfig};
use crate::repo::Db;

/// 活跃会话的运行时包装
struct ActiveSession {
    session: Arc<Mutex<Session>>,
    cancel: CancellationToken,
    event_tx: broadcast::Sender<AgentEvent>,
}

/// 会话管理器
pub struct SessionManager {
    sessions: DashMap<String, ActiveSession>,
    db: Option<Db>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self { sessions: DashMap::new(), db: None }
    }

    pub fn with_db(db: Db) -> Self {
        let mgr = Self { sessions: DashMap::new(), db: Some(db) };
        mgr.restore_from_db();
        mgr
    }

    fn restore_from_db(&self) {
        let Some(ref db) = self.db else { return };
        let conn = crate::repo::lock_db(db);
        match crate::repo::session_repo::list_sessions(&conn) {
            Ok(rows) => {
                for (id, config, _created_at) in rows {
                    let messages = crate::repo::session_repo::load_messages(&conn, &id).unwrap_or_default();
                    let mut session = Session::with_id(id.clone(), config);
                    session.messages = messages;
                    let (event_tx, _) = broadcast::channel(256);
                    self.sessions.insert(id, ActiveSession {
                        session: Arc::new(Mutex::new(session)),
                        cancel: CancellationToken::new(),
                        event_tx,
                    });
                }
                let count = self.sessions.len();
                if count > 0 { tracing::info!("已恢复 {} 个 Agent 会话", count); }
            }
            Err(e) => tracing::warn!("  恢复 Agent 会话失败: {}", e),
        }
    }

    pub fn create_session(&self, config: SessionConfig) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let session = Session::with_id(id.clone(), config.clone());
        let (event_tx, _) = broadcast::channel(256);

        if let Some(ref db) = self.db {
            let conn = crate::repo::lock_db(db);
            let now = crate::util::now_iso();
            if let Err(e) = crate::repo::session_repo::insert_session(&conn, &session.id, &config, &now) {
                tracing::warn!("  持久化 Agent 会话失败: {}", e);
            }
        }

        let id = session.id.clone();
        self.sessions.insert(id.clone(), ActiveSession {
            session: Arc::new(Mutex::new(session)),
            cancel: CancellationToken::new(),
            event_tx,
        });
        id
    }

    pub fn get_session(&self, id: &str) -> Option<Arc<Mutex<Session>>> {
        self.sessions.get(id).map(|e| e.session.clone())
    }

    pub fn get_event_sender(&self, id: &str) -> Option<EventSender> {
        self.sessions.get(id).map(|e| e.event_tx.clone())
    }

    pub fn get_cancel_token(&self, id: &str) -> Option<CancellationToken> {
        self.sessions.get(id).map(|e| e.cancel.clone())
    }

    pub fn destroy_session(&self, id: &str) -> bool {
        if let Some(entry) = self.sessions.get(id) { entry.cancel.cancel(); }
        let removed = self.sessions.remove(id).is_some();
        if removed {
            if let Some(ref db) = self.db {
                let conn = crate::repo::lock_db(db);
                if let Err(e) = crate::repo::session_repo::delete_session(&conn, id) {
                    tracing::warn!("  删除 Agent 会话记录失败: {}", e);
                }
            }
        }
        removed
    }

    pub fn list_sessions(&self) -> Vec<String> {
        self.sessions.iter().map(|e| e.key().clone()).collect()
    }

    pub fn save_messages(&self, session_id: &str, messages: &[Message]) {
        let Some(ref db) = self.db else { return };
        let conn = crate::repo::lock_db(db);
        let now = crate::util::now_iso();
        if let Err(e) = crate::repo::session_repo::replace_messages(&conn, session_id, messages, &now) {
            tracing::warn!("  持久化 Agent 消息失败: {}", e);
        }
        if let Err(e) = crate::repo::session_repo::touch_session(&conn, session_id, &now) {
            tracing::warn!("  更新 Agent 会话时间戳失败: {}", e);
        }
    }
}
