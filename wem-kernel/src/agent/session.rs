//! Session Manager — Agent 会话生命周期管理

use std::path::PathBuf;
use std::sync::Arc;
use std::collections::VecDeque;

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex};
use tokio_util::sync::CancellationToken;

use crate::agent::provider::Message;
use crate::repo::Db;

// ─── 会话状态 ──────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Running,
    WaitingApproval,
    Completed,
    Error,
}

// ─── 循环阶段 ──────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Initializing,
    PreparingTurn,
    StreamingModel,
    ExecutingTools,
    Completed,
    Cancelled,
    Failed,
}

impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Phase::Initializing => "initializing",
            Phase::PreparingTurn => "preparing_turn",
            Phase::StreamingModel => "streaming_model",
            Phase::ExecutingTools => "executing_tools",
            Phase::Completed => "completed",
            Phase::Cancelled => "cancelled",
            Phase::Failed => "failed",
        };
        f.write_str(name)
    }
}

impl Phase {
    pub fn from_loop_phase(lp: crate::agent::loop_runner::LoopPhase) -> Self {
        use crate::agent::loop_runner::LoopPhase;
        match lp {
            LoopPhase::Initializing => Phase::Initializing,
            LoopPhase::PreparingTurn => Phase::PreparingTurn,
            LoopPhase::StreamingModel => Phase::StreamingModel,
            LoopPhase::ExecutingTools => Phase::ExecutingTools,
            LoopPhase::Completed => Phase::Completed,
            LoopPhase::Cancelled => Phase::Cancelled,
            LoopPhase::Failed => Phase::Failed,
        }
    }
}

// ─── 会话配置 ──────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub model: String,
    pub temperature: f32,
    pub max_steps: u32,
    pub max_context_tokens: Option<u32>,
    pub allowed_tools: Vec<String>,
    pub system_prompt_override: Option<String>,
    pub working_dir: PathBuf,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            temperature: 0.3,
            max_steps: 50,
            max_context_tokens: None,
            allowed_tools: vec![],
            system_prompt_override: None,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }
}

// ─── SSE 事件 ──────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    TextDelta { text: String },
    ToolCallBegin { id: String, name: String, args: serde_json::Value },
    ToolCallEnd { id: String, result_summary: String },
    PermissionRequired { tool_name: String, args: serde_json::Value },
    StepProgress { step: u32, max_steps: u32 },
    PhaseChanged { phase: Phase },
    Done,
    Error { message: String },
}

// ─── 用户上下文 ────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_document_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_blocks: Option<Vec<BlockPreview>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockPreview {
    pub id: String,
}

// ─── 权限等待 ──────────────────────────────────────────────────

pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub tx: tokio::sync::oneshot::Sender<bool>,
}

// ─── 会话 ──────────────────────────────────────────────────────

pub struct Session {
    pub id: String,
    pub state: SessionState,
    pub messages: Vec<Message>,
    pub config: SessionConfig,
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
        Self {
            id,
            state: SessionState::Idle,
            messages: Vec::new(),
            config,
            pending_approval: None,
            user_context: UserContext::default(),
            active_request_id: None,
            recent_request_ids: VecDeque::new(),
        }
    }

    pub fn push_message(&mut self, msg: Message) {
        self.messages.push(msg);
    }

    pub fn set_state(&mut self, state: SessionState) {
        self.state = state;
    }

    pub fn begin_request(&mut self, request_id: Option<String>) {
        self.active_request_id = request_id;
    }

    pub fn active_request_id(&self) -> Option<&str> {
        self.active_request_id.as_deref()
    }

    pub fn is_request_processed(&self, request_id: &str) -> bool {
        self.recent_request_ids.iter().any(|id| id == request_id)
    }

    pub fn finish_request(&mut self) {
        let Some(request_id) = self.active_request_id.take() else {
            return;
        };
        if self.recent_request_ids.iter().any(|id| id == &request_id) {
            return;
        }
        self.recent_request_ids.push_back(request_id);
        while self.recent_request_ids.len() > MAX_RECENT_REQUEST_IDS {
            self.recent_request_ids.pop_front();
        }
    }
}

// ─── Session Manager ───────────────────────────────────────────

struct ActiveSession {
    session: Arc<Mutex<Session>>,
    cancel: CancellationToken,
    event_tx: broadcast::Sender<AgentEvent>,
}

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
                    let messages = crate::repo::session_repo::load_messages(&conn, &id)
                        .unwrap_or_default();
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
                if count > 0 {
                    println!("💬 已恢复 {} 个 Agent 会话", count);
                }
            }
            Err(e) => eprintln!("⚠️  恢复 Agent 会话失败: {}", e),
        }
    }

    pub fn create_session(&self, config: SessionConfig) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let session = Session::with_id(id.clone(), config.clone());
        let (event_tx, _) = broadcast::channel(256);

        if let Some(ref db) = self.db {
            let conn = crate::repo::lock_db(db);
            let now = crate::util::now_iso();
            if let Err(e) =
                crate::repo::session_repo::insert_session(&conn, &session.id, &config, &now)
            {
                eprintln!("⚠️  持久化 Agent 会话失败: {}", e);
            }
        }

        let id = session.id.clone();
        self.sessions.insert(
            id.clone(),
            ActiveSession {
                session: Arc::new(Mutex::new(session)),
                cancel: CancellationToken::new(),
                event_tx,
            },
        );
        id
    }

    pub fn get_session(&self, id: &str) -> Option<Arc<Mutex<Session>>> {
        self.sessions.get(id).map(|e| e.session.clone())
    }

    pub fn get_event_sender(&self, id: &str) -> Option<broadcast::Sender<AgentEvent>> {
        self.sessions.get(id).map(|e| e.event_tx.clone())
    }

    pub fn get_cancel_token(&self, id: &str) -> Option<CancellationToken> {
        self.sessions.get(id).map(|e| e.cancel.clone())
    }

    pub fn destroy_session(&self, id: &str) -> bool {
        if let Some(entry) = self.sessions.get(id) {
            entry.cancel.cancel();
        }
        let removed = self.sessions.remove(id).is_some();
        if removed {
            if let Some(ref db) = self.db {
                let conn = crate::repo::lock_db(db);
                if let Err(e) = crate::repo::session_repo::delete_session(&conn, id) {
                    eprintln!("⚠️  删除 Agent 会话记录失败: {}", e);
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
            eprintln!("⚠️  持久化 Agent 消息失败: {}", e);
        }
        if let Err(e) = crate::repo::session_repo::touch_session(&conn, session_id, &now) {
            eprintln!("⚠️  更新 Agent 会话时间戳失败: {}", e);
        }
    }
}
