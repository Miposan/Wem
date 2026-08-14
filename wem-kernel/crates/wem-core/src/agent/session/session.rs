//! Session — 单个会话的完整状态

use std::collections::VecDeque;
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::agent::permission::PermissionEngine;
use crate::agent::provider::Message;
use crate::agent::session::event::SessionState;
use crate::agent::session::types::{PendingApproval, SessionConfig, UserContext};

/// 单个会话的完整状态
pub struct Session {
    pub id: String,
    pub state: SessionState,
    pub messages: Vec<Message>,
    pub config: SessionConfig,
    pub permission: Arc<Mutex<PermissionEngine>>,
    pub pending_approval: Option<PendingApproval>,
    pub user_context: UserContext,
    active_request_id: Option<String>,
    recent_request_ids: VecDeque<String>,
}

const MAX_RECENT_REQUEST_IDS: usize = 128;

impl Session {
    pub fn new(config: SessionConfig) -> Self {
        Self::with_id(uuid::Uuid::new_v4().to_string(), config)
    }

    pub fn with_id(id: String, config: SessionConfig) -> Self {
        let permission = Arc::new(Mutex::new(PermissionEngine::new(&config.working_dir)));
        Self {
            id,
            state: SessionState::Idle,
            messages: Vec::new(),
            config,
            permission,
            pending_approval: None,
            user_context: UserContext::default(),
            active_request_id: None,
            recent_request_ids: VecDeque::new(),
        }
    }

    pub fn push_message(&mut self, msg: Message) { self.messages.push(msg); }
    pub fn set_state(&mut self, state: SessionState) { self.state = state; }

    pub fn begin_request(&mut self, request_id: Option<String>) { self.active_request_id = request_id; }
    pub fn active_request_id(&self) -> Option<&str> { self.active_request_id.as_deref() }

    pub fn is_request_processed(&self, request_id: &str) -> bool {
        self.recent_request_ids.iter().any(|id| id == request_id)
    }

    pub fn finish_request(&mut self) {
        let Some(request_id) = self.active_request_id.take() else { return };
        if self.recent_request_ids.iter().any(|id| id == &request_id) { return; }
        self.recent_request_ids.push_back(request_id);
        while self.recent_request_ids.len() > MAX_RECENT_REQUEST_IDS {
            self.recent_request_ids.pop_front();
        }
    }
}
