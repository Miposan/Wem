//! Session Manager — Agent 会话生命周期管理
//!
//! 管理所有活跃会话的创建、查找、销毁和消息持久化。
//! 会话数据存储在 DashMap（并发安全 HashMap）中，支持从数据库恢复。
//!
//! ## 会话结构
//!
//! 每个 Session 包含：
//! - 消息历史（Vec<Message>）
//! - 配置（模型、温度、工具列表等）
//! - 用户上下文（当前打开的文档、选中的 block）
//! - 权限等待状态（PendingApproval）
//!
//! ## 持久化
//!
//! 会话和消息在创建和更新时自动持久化到 SQLite。
//! 服务重启时通过 `restore_from_db()` 恢复历史会话。

use std::path::PathBuf;
use std::sync::Arc;
use std::collections::VecDeque;

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex};
use tokio_util::sync::CancellationToken;

use crate::agent::permission::{ApprovalDecision, DecisionReason, PermissionEngine, RuleUpdate};
use crate::agent::provider::Message;
use crate::repo::Db;

// ─── 会话状态 ──────────────────────────────────────────────────

/// 会话的生命周期状态
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,               // 空闲，等待用户消息
    Running,            // AgentLoop 正在执行
    WaitingApproval,    // 等待用户审批工具调用
    Completed,          // 当前请求已完成
    Error,              // 出错
}

// ─── 循环阶段 ──────────────────────────────────────────────────

/// AgentLoop 内部的阶段，通过 SSE 广播给前端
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

// ─── 会话摘要（列表 / 恢复用） ─────────────────────────────────

/// 历史会话摘要 — 供 CLI `/resume`、Web 会话列表展示。
/// 标题从首条用户消息派生（无独立 title 列，单一信息源）。
#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub message_count: u64,
}

// ─── SSE 事件 ──────────────────────────────────────────────────

/// 通过 broadcast channel 发出的事件，供 SSE 推送和前端消费。
/// 使用 serde tag = "type" 序列化为 `{"type": "text_delta", "text": "..."}`
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    TextDelta { text: String },                                       // LLM 输出的文本增量
    Thinking { text: String },                                        // 扩展思考增量（对标 Claude Code thinking）
    ToolCallBegin { id: String, name: String, args: serde_json::Value }, // 工具调用开始
    ToolCallEnd { id: String, result_summary: String },               // 工具调用结束（含结果摘要）
    PermissionRequired {
        tool_name: String,
        args: serde_json::Value,
        message: String,                   // 人可读说明（引擎生成，消费者直接展示）
        reason: DecisionReason,            // 结构化原因（UI 可据此着色/分支）
        suggestions: Vec<RuleUpdate>,      // 建议的快捷选项
    }, // 需要用户审批
    StepProgress { step: u32, max_steps: u32 },                       // 循环进度
    PhaseChanged { phase: Phase },                                    // 阶段变化
    Usage {                                                           // token 用量（状态栏 context% / 累计 tokens）
        input_tokens: u32,
        output_tokens: u32,
        context_used: u32,            // 当前上下文占用（= 本次 input_tokens）
        context_max: u32,             // 上下文窗口上限
    },
    Done,                                                             // 对话完成
    Error { message: String },                                        // 出错
}

// ─── 用户上下文 ────────────────────────────────────────────────

/// 前端传递的用户当前状态，注入到 system prompt 中。
/// 让 Agent 知道用户正在看什么文档、选中了什么内容。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_document_id: Option<String>,           // 当前打开的文档 ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_document_title: Option<String>,        // 当前打开的文档标题
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_blocks: Option<Vec<BlockPreview>>, // 用户选中的 block 列表
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockPreview {
    pub id: String,  // block ID，用于从数据库加载内容预览
}

// ─── 权限等待 ──────────────────────────────────────────────────

/// 等待用户审批的工具调用。
/// oneshot channel 用于将用户的审批决定传回 AgentLoop。
pub struct PendingApproval {
    pub tool_name: String,                          // 待审批的工具名
    pub args: serde_json::Value,                    // 工具参数
    pub tx: tokio::sync::oneshot::Sender<ApprovalDecision>, // 用户审批决定（四态）
}

// ─── 会话 ──────────────────────────────────────────────────────

/// 单个会话的完整状态
pub struct Session {
    pub id: String,                                 // 会话唯一 ID（UUID）
    pub state: SessionState,                        // 当前状态
    pub messages: Vec<Message>,                     // 对话历史
    pub config: SessionConfig,                      // 会话配置
    pub permission: Arc<Mutex<PermissionEngine>>,   // 权限引擎（模式 + 规则，session 级跨 chat 持久）
    pub pending_approval: Option<PendingApproval>,  // 当前等待审批的工具调用
    pub user_context: UserContext,                  // 前端传递的用户上下文
    active_request_id: Option<String>,              // 当前活跃请求的 ID（用于幂等）
    recent_request_ids: VecDeque<String>,           // 最近处理过的 request_id（防重复）
}

const MAX_RECENT_REQUEST_IDS: usize = 128;  // 保留最近 128 个 request_id

impl Session {
    pub fn new(config: SessionConfig) -> Self {
        Self::with_id(uuid::Uuid::new_v4().to_string(), config)
    }

    pub fn with_id(id: String, config: SessionConfig) -> Self {
        // 权限引擎 session 级唯一：从 working_dir 加载 Global+Project 配置，模式/Session 规则跨 chat 持久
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

/// 活跃会话的运行时包装
struct ActiveSession {
    session: Arc<Mutex<Session>>,                  // 会话状态（被 AgentLoop 和 handler 共享）
    cancel: CancellationToken,                     // 取消令牌（abort 时触发）
    event_tx: broadcast::Sender<AgentEvent>,       // 事件广播发送端
}

/// 会话管理器，管理所有活跃会话的生命周期。
/// 使用 DashMap 实现并发安全的会话查找和创建。
pub struct SessionManager {
    sessions: DashMap<String, ActiveSession>,       // session_id → ActiveSession
    db: Option<Db>,                                 // 数据库（可选，用于持久化）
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
