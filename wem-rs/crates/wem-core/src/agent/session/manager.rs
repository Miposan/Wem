//! SessionManager — Session 数据 CRUD + AgentRuntime 生命周期管理

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{broadcast, Mutex};
use tokio_util::sync::CancellationToken;

use wem_protocol::event::AgentEvent;
use wem_protocol::session::{AgentConfig, SessionSummary};

use crate::agent::provider::Message;
use crate::agent::session::runtime::AgentRuntime;
use crate::agent::session::history::Session;
use crate::repo::Db;

/// 活跃 agent 的运行时包装：session（历史）+ runtime（状态）+ 通信管道
struct ActiveAgent {
    session: Arc<Mutex<Session>>,
    runtime: Arc<Mutex<AgentRuntime>>,
    /// 取消令牌：直接访问，无需锁（abort/destroy 需要同步触发）
    cancel: CancellationToken,
    /// 事件广播：直接访问，无需锁（subscribe 不该阻塞）
    event_tx: broadcast::Sender<AgentEvent>,
}

pub struct SessionManager {
    agents: DashMap<String, ActiveAgent>,
    db: Option<Db>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self { agents: DashMap::new(), db: None }
    }

    pub fn with_db(db: Db) -> Self {
        let mgr = Self { agents: DashMap::new(), db: Some(db) };
        mgr.restore_from_db();
        mgr
    }

    /// 从 DB 恢复历史会话到内存（daemon 重启后 /resume 可用）
    fn restore_from_db(&self) {
        let Some(ref db) = self.db else { return };
        let conn = crate::repo::lock_db(db);
        match crate::repo::session_repo::list_sessions(&conn) {
            Ok(rows) => {
                for (id, config, _created_at) in rows {
                    let messages = crate::repo::session_repo::load_messages(&conn, &id).unwrap_or_default();
                    let workspace = if config.working_dir.as_os_str().is_empty() {
                        None
                    } else {
                        Some(config.working_dir.clone())
                    };
                    let mut session = Session::new(id.clone(), workspace);
                    session.messages = messages;
                    let runtime = AgentRuntime::new(id.clone(), config);
                    let (event_tx, _) = broadcast::channel(256);
                    self.agents.insert(id, ActiveAgent {
                        session: Arc::new(Mutex::new(session)),
                        runtime: Arc::new(Mutex::new(runtime)),
                        cancel: CancellationToken::new(),
                        event_tx,
                    });
                }
                let count = self.agents.len();
                if count > 0 { tracing::info!("已恢复 {} 个 Agent 会话", count); }
            }
            Err(e) => tracing::warn!("恢复 Agent 会话失败: {e}"),
        }
    }

    pub fn create_session(&self, config: AgentConfig) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let workspace = if config.working_dir.as_os_str().is_empty() {
            None
        } else {
            Some(config.working_dir.clone())
        };
        let session = Session::new(id.clone(), workspace);
        let runtime = AgentRuntime::new(id.clone(), config.clone());
        let (event_tx, _) = broadcast::channel(256);
        let cancel = CancellationToken::new();

        if let Some(ref db) = self.db {
            let conn = crate::repo::lock_db(db);
            let now = crate::util::now_iso();
            if let Err(e) = crate::repo::session_repo::insert_session(&conn, &id, &config, &now) {
                tracing::warn!("持久化 Agent 会话失败: {e}");
            }
        }

        self.agents.insert(id.clone(), ActiveAgent {
            session: Arc::new(Mutex::new(session)),
            runtime: Arc::new(Mutex::new(runtime)),
            cancel,
            event_tx,
        });
        id
    }

    pub fn get_session(&self, id: &str) -> Option<Arc<Mutex<Session>>> {
        self.agents.get(id).map(|e| e.session.clone())
    }

    pub fn get_runtime(&self, id: &str) -> Option<Arc<Mutex<AgentRuntime>>> {
        self.agents.get(id).map(|e| e.runtime.clone())
    }

    pub fn get_cancel_token(&self, id: &str) -> Option<CancellationToken> {
        self.agents.get(id).map(|e| e.cancel.clone())
    }

    pub fn get_event_sender(&self, id: &str) -> Option<broadcast::Sender<AgentEvent>> {
        self.agents.get(id).map(|e| e.event_tx.clone())
    }

    /// 销毁会话：先取消运行中的 AgentLoop，再移除
    pub fn destroy_session(&self, id: &str) -> bool {
        if let Some(entry) = self.agents.get(id) {
            entry.cancel.cancel();
        }
        let removed = self.agents.remove(id).is_some();
        if removed
            && let Some(ref db) = self.db {
                let conn = crate::repo::lock_db(db);
                if let Err(e) = crate::repo::session_repo::delete_session(&conn, id) {
                    tracing::warn!("删除 Agent 会话记录失败: {e}");
                }
            }
        removed
    }

    pub fn list_sessions(&self) -> Vec<String> {
        self.agents.iter().map(|e| e.key().clone()).collect()
    }

    pub fn save_messages(&self, session_id: &str, messages: &[Message]) {
        let Some(ref db) = self.db else { return };
        let conn = crate::repo::lock_db(db);
        let now = crate::util::now_iso();
        if let Err(e) = crate::repo::session_repo::replace_messages(&conn, session_id, messages, &now) {
            tracing::warn!("持久化 Agent 消息失败: {e}");
        }
        if let Err(e) = crate::repo::session_repo::touch_session(&conn, session_id, &now) {
            tracing::warn!("更新 Agent 会话时间戳失败: {e}");
        }
    }

    pub fn list_session_summaries(&self, workspace: Option<&str>) -> Vec<SessionSummary> {
        let Some(ref db) = self.db else { return Vec::new() };
        let conn = crate::repo::lock_db(db);
        crate::repo::session_repo::list_session_summaries(&conn, workspace).unwrap_or_default()
    }
}
