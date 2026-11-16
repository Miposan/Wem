//! 后台命令/结果总线
//!
//! UI 线程只负责把用户动作变成 BackendCommand，不等待 RPC。总线按 lane
//! 调度：同一会话的有序状态变更串行执行，不同会话 / 只读查询可以并发。
//! 每条结果都带请求 id 与会话代次，App 回填时拒绝过期响应。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Duration;

use wem_protocol::event::{AgentEvent, QuestionAnswer};
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::{
    AgentHistoryPage, CreateSessionRequest, RewindPoint, SessionSnapshot, SessionSummary,
    TaskOutputResult,
};
use wem_protocol::stats::StatsSnapshot;

use crate::app::{App, AppPhase, ChatEntry, ObserveTarget, session_ops};
use crate::daemon_api::DaemonApi;

const LANE_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// 执行 lane。相同 lane 的命令严格按提交顺序执行；不同 lane 并发。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Lane {
    Concurrent,
    Chat(String),
    SubChat(String, String),
    Session(String),
    Config,
    TaskOutput(String, String),
}

/// 可去重 / 可判定 latest 的请求类别。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum RequestKey {
    Permission(String, String),
    Question(String),
    SessionsList,
    Resume,
    CreateSession,
    DestroySession(String),
    Dequeue(String),
    Clear(String),
    Search(String),
    RewindPoints(String),
    Rewind(String),
    Stats,
    Permissions(String),
    Compact(String),
    Diff,
    ConfigOpen,
    ConfigFetch,
    ConfigSave,
    AgentArchive(String, String),
    ContextSnapshot(String, String),
    TaskOutput(String, String),
    Stop(String, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestPolicy {
    /// 全部执行，结果按 lane 顺序返回。
    Queue,
    /// 同类只能有一个在途；适合轮询和重复按键。
    SingleFlight,
    /// 允许并发，但只有最后提交的请求可以回填。
    Latest,
}

/// 由 UI 线程创建、后台总线执行的后端命令。
#[derive(Debug)]
pub(crate) enum BackendCommand {
    Abort {
        session_id: String,
    },
    Chat {
        session_id: String,
        working_dir: PathBuf,
        text: String,
    },
    SubAgentChat {
        session_id: String,
        agent_id: String,
        text: String,
    },
    Permission {
        session_id: String,
        approval_id: String,
        decision: ApprovalDecision,
    },
    Question {
        session_id: String,
        answers: Option<Vec<QuestionAnswer>>,
    },
    LoadSession {
        session_id: String,
    },
    CreateSession {
        request: CreateSessionRequest,
    },
    DestroySession {
        session_id: String,
    },
    ListSessions {
        workspace: Option<String>,
    },
    SetModel {
        session_id: String,
        model: String,
    },
    SetDefaultModel {
        model: String,
    },
    Dequeue {
        session_id: String,
        ids: Vec<String>,
    },
    Clear {
        session_id: String,
    },
    Search {
        session_id: String,
        query: String,
    },
    RewindPoints {
        session_id: String,
    },
    Rewind {
        session_id: String,
        point_id: String,
    },
    Stats,
    Permissions {
        session_id: String,
    },
    Compact {
        session_id: String,
    },
    Diff {
        working_dir: PathBuf,
    },
    ReadAgentConfig,
    WriteAgentConfig {
        session_id: String,
        agent: serde_json::Value,
        old_default: String,
    },
    ProviderModels {
        provider: serde_json::Value,
    },
    AgentArchive {
        session_id: String,
        agent_id: String,
    },
    ContextSnapshot {
        session_id: String,
        agent_id: String,
    },
    TaskOutput {
        session_id: String,
        task_id: String,
        offset: Option<usize>,
    },
    StopObserved {
        session_id: String,
        target: ObserveTarget,
    },
}

impl BackendCommand {
    fn lane(&self) -> Lane {
        match self {
            Self::Chat { session_id, .. } => Lane::Chat(session_id.clone()),
            Self::SubAgentChat {
                session_id,
                agent_id,
                ..
            } => Lane::SubChat(session_id.clone(), agent_id.clone()),
            Self::Permission { session_id, .. }
            | Self::Question { session_id, .. }
            | Self::SetModel { session_id, .. }
            | Self::Dequeue { session_id, .. }
            | Self::Clear { session_id }
            | Self::Rewind { session_id, .. }
            | Self::Compact { session_id } => Lane::Session(session_id.clone()),
            Self::WriteAgentConfig { .. }
            | Self::SetDefaultModel { .. }
            | Self::ProviderModels { .. } => Lane::Config,
            Self::TaskOutput {
                session_id,
                task_id,
                ..
            } => Lane::TaskOutput(session_id.clone(), task_id.clone()),
            Self::Abort { .. }
            | Self::LoadSession { .. }
            | Self::CreateSession { .. }
            | Self::DestroySession { .. }
            | Self::ListSessions { .. }
            | Self::Search { .. }
            | Self::RewindPoints { .. }
            | Self::Stats
            | Self::Permissions { .. }
            | Self::Diff { .. }
            | Self::ReadAgentConfig
            | Self::AgentArchive { .. }
            | Self::ContextSnapshot { .. }
            | Self::StopObserved { .. } => Lane::Concurrent,
        }
    }

    fn request_key(&self) -> Option<RequestKey> {
        match self {
            Self::Permission {
                session_id,
                approval_id,
                ..
            } => Some(RequestKey::Permission(
                session_id.clone(),
                approval_id.clone(),
            )),
            Self::Question { session_id, .. } => Some(RequestKey::Question(session_id.clone())),
            Self::LoadSession { .. } => Some(RequestKey::Resume),
            Self::CreateSession { .. } => Some(RequestKey::CreateSession),
            Self::DestroySession { session_id } => {
                Some(RequestKey::DestroySession(session_id.clone()))
            }
            Self::ListSessions { .. } => Some(RequestKey::SessionsList),
            Self::Dequeue { session_id, .. } => Some(RequestKey::Dequeue(session_id.clone())),
            Self::Clear { session_id } => Some(RequestKey::Clear(session_id.clone())),
            Self::Search { session_id, .. } => Some(RequestKey::Search(session_id.clone())),
            Self::RewindPoints { session_id } => Some(RequestKey::RewindPoints(session_id.clone())),
            Self::Rewind { session_id, .. } => Some(RequestKey::Rewind(session_id.clone())),
            Self::Stats => Some(RequestKey::Stats),
            Self::Permissions { session_id } => Some(RequestKey::Permissions(session_id.clone())),
            Self::Compact { session_id } => Some(RequestKey::Compact(session_id.clone())),
            Self::Diff { .. } => Some(RequestKey::Diff),
            Self::ReadAgentConfig => Some(RequestKey::ConfigOpen),
            Self::WriteAgentConfig { .. } => Some(RequestKey::ConfigSave),
            Self::ProviderModels { .. } => Some(RequestKey::ConfigFetch),
            Self::AgentArchive {
                session_id,
                agent_id,
            } => Some(RequestKey::AgentArchive(
                session_id.clone(),
                agent_id.clone(),
            )),
            Self::ContextSnapshot {
                session_id,
                agent_id,
            } => Some(RequestKey::ContextSnapshot(
                session_id.clone(),
                agent_id.clone(),
            )),
            Self::TaskOutput {
                session_id,
                task_id,
                ..
            } => Some(RequestKey::TaskOutput(session_id.clone(), task_id.clone())),
            Self::StopObserved { session_id, target } => Some(RequestKey::Stop(
                session_id.clone(),
                observe_target_key(target),
            )),
            Self::Abort { .. }
            | Self::Chat { .. }
            | Self::SubAgentChat { .. }
            | Self::SetModel { .. }
            | Self::SetDefaultModel { .. } => None,
        }
    }

    fn cancel_sensitive(&self) -> bool {
        matches!(
            self,
            Self::Chat { .. }
                | Self::SubAgentChat { .. }
                | Self::Permission { .. }
                | Self::Question { .. }
        )
    }

    fn policy(&self) -> RequestPolicy {
        match self {
            Self::Abort { .. }
            | Self::Chat { .. }
            | Self::SubAgentChat { .. }
            | Self::SetModel { .. }
            | Self::SetDefaultModel { .. } => RequestPolicy::Queue,
            Self::LoadSession { .. }
            | Self::ListSessions { .. }
            | Self::Search { .. }
            | Self::RewindPoints { .. }
            | Self::WriteAgentConfig { .. } => RequestPolicy::Latest,
            Self::Permission { .. }
            | Self::Question { .. }
            | Self::CreateSession { .. }
            | Self::DestroySession { .. }
            | Self::Dequeue { .. }
            | Self::Clear { .. }
            | Self::Rewind { .. }
            | Self::Stats
            | Self::Permissions { .. }
            | Self::Compact { .. }
            | Self::Diff { .. }
            | Self::ReadAgentConfig
            | Self::ProviderModels { .. }
            | Self::AgentArchive { .. }
            | Self::ContextSnapshot { .. }
            | Self::TaskOutput { .. }
            | Self::StopObserved { .. } => RequestPolicy::SingleFlight,
        }
    }
}

pub(crate) struct CommandEnvelope {
    pub(crate) request_id: u64,
    pub(crate) session_generation: u64,
    pub(crate) cancel_epoch: u64,
    pub(crate) cancel_sensitive: bool,
    pub(crate) key: Option<RequestKey>,
    pub(crate) command: BackendCommand,
}

/// 后台执行结果。key 和代次用于在 UI 线程丢弃旧请求。
pub(crate) struct CommandResult {
    request_id: u64,
    session_generation: u64,
    key: Option<RequestKey>,
    outcome: CommandOutcome,
}

pub(crate) enum CommandOutcome {
    Aborted(Result<(), String>),
    ChatStarted {
        result: Result<broadcast::Receiver<AgentEvent>, String>,
    },
    SubAgentMessageSent {
        agent_id: String,
        result: Result<(), String>,
    },
    PermissionResolved {
        approval_id: String,
        label: String,
        result: Result<(), String>,
    },
    QuestionResolved {
        label: String,
        result: Result<(), String>,
    },
    SessionLoaded {
        session_id: String,
        result: Result<Box<SessionSnapshot>, String>,
    },
    SessionCreated(Result<String, String>),
    SessionDestroyed {
        session_id: String,
        result: Result<(), String>,
    },
    SessionsListed {
        workspace: Option<String>,
        result: Result<Vec<SessionSummary>, String>,
    },
    ModelSet {
        model: String,
        result: Result<(), String>,
    },
    DefaultModelSet {
        model: String,
        result: Result<(), String>,
    },
    QueueRecovered(Vec<String>),
    SessionCleared(Result<(), String>),
    HistorySearched {
        query: String,
        result: Result<Vec<String>, String>,
    },
    RewindPointsLoaded(Result<Vec<RewindPoint>, String>),
    RewindApplied(Result<(), String>),
    StatsLoaded(Result<StatsSnapshot, String>),
    PermissionsLoaded(Result<wem_protocol::permission::PermissionSnapshot, String>),
    CompactionFinished(Result<(), String>),
    DiffFinished(Option<String>),
    AgentConfigLoaded(Result<serde_json::Value, String>),
    ConfigSaved {
        write: Result<(), String>,
        refreshed: Option<serde_json::Value>,
        models: Option<Vec<String>>,
        switched: Option<(String, Result<(), String>)>,
    },
    ProviderModelsLoaded(Result<Vec<String>, String>),
    AgentArchiveLoaded {
        agent_id: String,
        result: Result<AgentHistoryPage, String>,
    },
    ContextSnapshotLoaded(Result<wem_protocol::context::ContextSnapshot, String>),
    TaskOutputLoaded {
        task_id: String,
        result: Result<TaskOutputResult, String>,
    },
    StopFinished {
        target: ObserveTarget,
        result: Result<StopResult, String>,
    },
}

pub(crate) enum StopResult {
    SubAgentCancelled,
    TaskStopped(bool),
}

/// UI 侧异步请求状态：请求编号、代次、去重与 outbox。
pub(crate) struct AsyncState {
    next_request_id: u64,
    session_generation: Arc<AtomicU64>,
    cancel_epoch: Arc<AtomicU64>,
    in_flight: HashMap<RequestKey, u64>,
    latest: HashMap<RequestKey, u64>,
    outbox: Vec<CommandEnvelope>,
}

impl Default for AsyncState {
    fn default() -> Self {
        Self {
            next_request_id: 0,
            session_generation: Arc::new(AtomicU64::new(0)),
            cancel_epoch: Arc::new(AtomicU64::new(0)),
            in_flight: HashMap::new(),
            latest: HashMap::new(),
            outbox: Vec::new(),
        }
    }
}

impl AsyncState {
    fn enqueue(&mut self, command: BackendCommand) -> bool {
        let key = command.request_key();
        let policy = command.policy();
        let cancel_sensitive = command.cancel_sensitive();
        if policy == RequestPolicy::SingleFlight
            && key
                .as_ref()
                .is_some_and(|key| self.in_flight.contains_key(key))
        {
            return false;
        }
        self.next_request_id = self.next_request_id.saturating_add(1);
        let request_id = self.next_request_id;
        if let Some(key) = &key {
            self.in_flight.insert(key.clone(), request_id);
            if policy == RequestPolicy::Latest {
                self.latest.insert(key.clone(), request_id);
            }
        }
        self.outbox.push(CommandEnvelope {
            request_id,
            session_generation: self.session_generation.load(Ordering::Acquire),
            cancel_epoch: self.cancel_epoch.load(Ordering::Acquire),
            cancel_sensitive,
            key,
            command,
        });
        true
    }

    fn finish(&mut self, result: &CommandResult) -> bool {
        if let Some(key) = &result.key
            && self.in_flight.get(key) == Some(&result.request_id)
        {
            self.in_flight.remove(key);
        }
        if result.session_generation != self.session_generation.load(Ordering::Acquire) {
            return false;
        }
        if let Some(key) = &result.key
            && self
                .latest
                .get(key)
                .is_some_and(|latest| *latest != result.request_id)
        {
            return false;
        }
        true
    }

    /// 撤取消费回合：令尚未执行的发送 / 审批 / 问答命令失效。
    fn begin_cancel(&mut self, session_id: &str) {
        self.cancel_epoch.fetch_add(1, Ordering::AcqRel);
        self.in_flight.retain(|key, _| {
            !matches!(
                key,
                RequestKey::Permission(id, _) if id == session_id
            )
        });
        self.in_flight
            .remove(&RequestKey::Question(session_id.to_string()));
    }

    /// 会话切换 / 返回启动页：立刻作废旧代次、未提交的命令和去重表。
    fn invalidate_session(&mut self) {
        self.session_generation.fetch_add(1, Ordering::AcqRel);
        self.in_flight.clear();
        self.latest.clear();
        self.outbox.clear();
    }
}

impl App {
    /// UI 线程提交命令；单飞类请求被在途同类请求挡住时返回 false。
    pub(crate) fn request_backend(&mut self, command: BackendCommand) -> bool {
        self.async_state.enqueue(command)
    }

    pub(crate) fn drain_backend_commands(&mut self) -> Vec<CommandEnvelope> {
        std::mem::take(&mut self.async_state.outbox)
    }

    /// 离开 / 切换会话时统一作废旧代次，避免旧 RPC 晚到覆盖新视图。
    pub(crate) fn invalidate_session_requests(&mut self) {
        self.async_state.invalidate_session();
    }

    pub(crate) fn session_generation_handle(&self) -> Arc<AtomicU64> {
        self.async_state.session_generation.clone()
    }

    pub(crate) fn cancel_epoch_handle(&self) -> Arc<AtomicU64> {
        self.async_state.cancel_epoch.clone()
    }

    pub(crate) fn begin_cancel_epoch(&mut self) {
        let session_id = self.agent.session_id.clone();
        self.async_state.begin_cancel(&session_id);
    }

    /// 应用后台结果。过期会话或非 latest 结果在这里被静默丢弃。
    pub(crate) fn apply_backend_result(&mut self, result: CommandResult) {
        if !self.async_state.finish(&result) {
            return;
        }
        let changed = match result.outcome {
            CommandOutcome::Aborted(result) => {
                if let Err(e) = result {
                    self.toast = Some((format!("取消失败：{e}"), std::time::Instant::now()));
                }
                true
            }
            CommandOutcome::ChatStarted { result } => {
                match result {
                    Ok(rx) => {
                        self.run_started = Some(std::time::Instant::now());
                        if self.agent.rx.is_none() {
                            self.agent.rx = Some(rx);
                        }
                    }
                    Err(e) => {
                        self.main.chat.push_entry(ChatEntry::Error {
                            text: format!("启动对话失败：{e}"),
                        });
                        if self.phase != AppPhase::Cancelling {
                            self.phase = AppPhase::Idle;
                        }
                    }
                }
                true
            }
            CommandOutcome::SubAgentMessageSent { agent_id, result } => {
                if let Err(e) = result
                    && let Some(view) = self.units.views.get_mut(&agent_id)
                {
                    view.chat.push_entry(ChatEntry::Error {
                        text: format!("发送给子 agent 失败：{e}"),
                    });
                }
                true
            }
            CommandOutcome::PermissionResolved {
                approval_id,
                label,
                result,
            } => {
                if self.phase != AppPhase::Cancelling {
                    let current = self
                        .agent
                        .pending_permission_ctx
                        .as_ref()
                        .is_some_and(|ctx| ctx.approval_id == approval_id);
                    match result {
                        Ok(()) if current => {
                            self.agent.pending_permission_ctx = None;
                            self.main
                                .chat
                                .push_entry(ChatEntry::SystemInfo { text: label });
                        }
                        Err(e) if current => {
                            self.phase = AppPhase::WaitingPermission;
                            self.main.chat.push_entry(ChatEntry::Error {
                                text: format!("审批失败：{e}（请再按一次）"),
                            });
                        }
                        Ok(()) | Err(_) => {}
                    }
                }
                true
            }
            CommandOutcome::QuestionResolved { label, result } => {
                if self.phase != AppPhase::Cancelling {
                    match result {
                        Ok(()) => {
                            self.agent.pending_question = None;
                            self.main
                                .chat
                                .push_entry(ChatEntry::SystemInfo { text: label });
                        }
                        Err(e) => {
                            self.phase = AppPhase::WaitingQuestion;
                            if let Some(q) = self.agent.pending_question.as_mut() {
                                q.submitted = None;
                            }
                            self.main.chat.push_entry(ChatEntry::Error {
                                text: format!("回答失败：{e}（请再按一次）"),
                            });
                        }
                    }
                }
                true
            }
            CommandOutcome::SessionLoaded { session_id, result } => {
                self.apply_loaded_session(session_id, result)
            }
            CommandOutcome::SessionCreated(result) => {
                match result {
                    Ok(session_id) => self.request_resume_session(session_id),
                    Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("创建会话失败：{e}"),
                    }),
                }
                true
            }
            CommandOutcome::SessionDestroyed { session_id, result } => {
                self.apply_destroyed_session(session_id, result)
            }
            CommandOutcome::SessionsListed { workspace, result } => {
                let scope_matches = match self.landing_state.scope {
                    crate::app::LandingScope::Project => workspace.is_some(),
                    crate::app::LandingScope::All => workspace.is_none(),
                };
                if scope_matches {
                    self.landing_state.sessions = result.unwrap_or_default();
                    self.landing_state.selected = 0;
                    self.landing_state.filter.clear();
                }
                true
            }
            CommandOutcome::ModelSet { model, result } => {
                match result {
                    Ok(()) => {
                        self.env.model = model.clone();
                        self.main.chat.push_entry(ChatEntry::SystemInfo {
                            text: format!("✓ 模型切换 → {model}"),
                        });
                    }
                    Err(e) => self.main.chat.push_entry(ChatEntry::Error { text: e }),
                }
                true
            }
            CommandOutcome::DefaultModelSet { model, result } => {
                match result {
                    Ok(()) => self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!("✓ 已设为全局默认模型 → {model}（新会话生效）"),
                    }),
                    Err(e) => self.main.chat.push_entry(ChatEntry::Error { text: e }),
                }
                true
            }
            CommandOutcome::QueueRecovered(texts) => {
                if !texts.is_empty() {
                    self.input.insert_text(&texts.join(
                        "

",
                    ));
                    self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!(
                            "已取回 {} 条排队消息（在输入框，可编辑后重发）",
                            texts.len()
                        ),
                    });
                }
                true
            }
            CommandOutcome::SessionCleared(result) => {
                match result {
                    Ok(()) => {
                        self.history_window.clear();
                        self.main.chat.push_entry(ChatEntry::SystemInfo {
                            text: "已清空对话".into(),
                        });
                    }
                    Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("清空服务端上下文失败：{e}（本地已清，切换会话可对齐）"),
                    }),
                }
                true
            }
            CommandOutcome::HistorySearched { query, result } => {
                match result {
                    Ok(hits) if hits.is_empty() => {
                        self.main.chat.push_entry(ChatEntry::SystemInfo {
                            text: format!("🔍 未找到：{query}"),
                        });
                    }
                    Ok(hits) => {
                        let mut text = format!("🔍 「{query}」命中 {} 条：", hits.len());
                        for (i, hit) in hits.iter().take(10).enumerate() {
                            let one = hit.replace('\n', " ");
                            let cut = one.floor_char_boundary(one.len().min(120));
                            text.push_str(&format!(
                                "
  {}. {}",
                                i + 1,
                                &one[..cut]
                            ));
                        }
                        if hits.len() > 10 {
                            text.push_str(
                                "
  …（只显示前 10 条）",
                            );
                        }
                        self.main.chat.push_entry(ChatEntry::SystemInfo { text });
                        self.main.scroll.auto_follow = true;
                    }
                    Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("检索失败：{e}"),
                    }),
                }
                true
            }
            CommandOutcome::RewindPointsLoaded(result) => {
                match result {
                    Ok(items) => {
                        self.picker.rewind_points = items;
                        self.picker.rewind_points.reverse();
                        if self.picker.rewind_points.is_empty() {
                            self.main.chat.push_entry(ChatEntry::SystemInfo {
                                text: "本会话尚无可回退的对话边界".into(),
                            });
                        } else {
                            self.picker.selected = 0;
                            self.picker.open(crate::app::OverlayKind::Rewind);
                        }
                    }
                    Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("回退点列表拉取失败：{e}"),
                    }),
                }
                true
            }
            CommandOutcome::RewindApplied(result) => {
                if let Err(e) = result {
                    self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("撤销失败：{e}"),
                    });
                }
                true
            }
            CommandOutcome::StatsLoaded(result) => {
                self.apply_stats_result(result);
                true
            }
            CommandOutcome::PermissionsLoaded(result) => {
                self.apply_permissions_result(result);
                true
            }
            CommandOutcome::CompactionFinished(result) => {
                match result {
                    Ok(()) => self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: "✓ 上下文已压缩：旧对话收进摘要，窗口已释放".into(),
                    }),
                    Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("compact 失败: {e}"),
                    }),
                }
                true
            }
            CommandOutcome::DiffFinished(diff) => {
                match diff {
                    Some(text) => self.main.chat.push_entry(ChatEntry::SystemInfo { text }),
                    None => self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: "无未提交改动（或非 git 仓库）".into(),
                    }),
                }
                true
            }
            CommandOutcome::AgentConfigLoaded(result) => {
                self.apply_agent_config(result);
                true
            }
            CommandOutcome::ConfigSaved {
                write,
                refreshed,
                models,
                switched,
            } => {
                self.apply_saved_config(write, refreshed, models, switched);
                true
            }
            CommandOutcome::ProviderModelsLoaded(result) => {
                self.apply_provider_models(result);
                true
            }
            CommandOutcome::AgentArchiveLoaded { agent_id, result } => {
                self.apply_agent_archive(agent_id, result);
                true
            }
            CommandOutcome::ContextSnapshotLoaded(result) => {
                match result {
                    Ok(inspection) => {
                        self.context_view.open(inspection);
                    }
                    Err(error) => {
                        let was_open = self.context_view.open;
                        self.context_view.close();
                        if was_open {
                            self.toast = Some((
                                format!("上下文刷新失败：{error}"),
                                std::time::Instant::now(),
                            ));
                        } else {
                            self.main.chat.push_entry(ChatEntry::Error {
                                text: format!("上下文读取失败：{error}"),
                            });
                        }
                    }
                }
                true
            }
            CommandOutcome::TaskOutputLoaded { task_id, result } => {
                self.apply_task_output(task_id, result);
                true
            }
            CommandOutcome::StopFinished { target, result } => {
                self.apply_stop_result(target, result);
                true
            }
        };
        if changed {
            self.needs_redraw = true;
        }
    }

    fn apply_loaded_session(
        &mut self,
        session_id: String,
        content: Result<Box<SessionSnapshot>, String>,
    ) -> bool {
        let content = match content {
            Ok(content) => content,
            Err(e) => {
                self.main.chat.push_entry(ChatEntry::Error {
                    text: format!("会话不存在：{e}"),
                });
                self.picker.close();
                return true;
            }
        };
        let history_window =
            crate::app::session_ops::HistoryWindow::new(session_ops::snapshot_messages(&content));
        let entries = history_window.entries();
        let restored_truncated = history_window.has_older();
        // 切会话才清用量；同会话重订阅（断线恢复 / 事件滞后触发的快照重取）
        // 保留本地已显示的 ctx%——无条件 reset 再回填，快照缺用量时会显示 0%
        let switched = self.agent.session_id != session_id;
        if !content.main_agent.config.model.is_empty() {
            self.env.model = content.main_agent.config.model.clone();
        }
        self.agent.session_id = session_id.clone();
        self.agent.client.set_focus(&session_id);
        self.units = crate::app::UnitsState::new();
        self.units.apply_roster(content.roster.clone());
        self.context_view.close();
        self.agent.queued_inputs.clear();
        self.run_started = None;
        self.restore_usage_after_load(switched, content.main_agent.usage);
        self.save_state();
        self.main.chat.set_entries(entries);
        self.history_window = history_window;
        // 同一个会话的重建（事件滞后/断线恢复）不能砸掉正在跑的现场：
        // 快照里没有流式缓冲，清掉就等于把模型正在输出的字抹了
        if switched {
            self.main.chat.streaming_text.clear();
            self.main.chat.streaming_thinking.clear();
        }
        // 只有真的换了会话才重置「人在哪儿」：同一会话的滞后重建若清掉
        // 草稿、拉回首行、把 phase 打回 Idle，用户看到的就是「对话中途
        // 自己跳了一下」——而模型可能还在跑
        if switched {
            self.input.clear();
            self.main.scroll.offset = 0;
            self.main.scroll.auto_follow = true;
            self.picker.close();
            self.landing = false;
            self.phase = AppPhase::Idle;
        }
        self.async_state.invalidate_session();
        if restored_truncated {
            self.toast = Some((
                "已显示最近记录；向上滚动继续加载更早历史".into(),
                std::time::Instant::now(),
            ));
        }
        true
    }

    /// 重订阅 / 切会话后的用量恢复。切了会话才清空；快照只在携带真实观测值
    /// 时回填——同会话重订阅把本地 ctx% 冲成 0 是「中断后状态栏归零」的来源
    fn restore_usage_after_load(
        &mut self,
        switched: bool,
        usage: wem_protocol::session::AgentUsageSnapshot,
    ) {
        if switched {
            self.env.reset_usage();
        }
        if usage.context_max > 0 && usage.context_used > 0 {
            self.env
                .restore_context_usage(usage.context_used, usage.context_max);
        }
    }

    fn apply_destroyed_session(&mut self, session_id: String, result: Result<(), String>) -> bool {
        if let Err(e) = result {
            self.main.chat.push_entry(ChatEntry::Error {
                text: format!("删除会话失败：{e}"),
            });
            return true;
        }
        self.landing_state
            .sessions
            .retain(|session| session.id != session_id);
        if self.agent.session_id == session_id {
            self.main.chat.push_entry(ChatEntry::SystemInfo {
                text: "当前会话已删除，正在开启新会话…".into(),
            });
            self.request_new_session();
        }
        let n = self.landing_state.filtered_sessions().len();
        if n == 0 {
            self.picker.close();
        } else if self.landing_state.selected >= n {
            self.landing_state.selected = n - 1;
        }
        true
    }
}

pub(crate) struct CommandBus {
    tx: mpsc::UnboundedSender<CommandEnvelope>,
    result_rx: mpsc::UnboundedReceiver<CommandResult>,
    shutdown_tx: watch::Sender<bool>,
    actor: JoinHandle<()>,
    stopped: bool,
}

struct LaneWorker {
    id: u64,
    tx: mpsc::UnboundedSender<CommandEnvelope>,
}

impl CommandBus {
    #[cfg(test)]
    pub(crate) fn spawn(client: Arc<dyn DaemonApi>) -> Self {
        Self::spawn_with_epochs(
            client,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
        )
    }

    pub(crate) fn spawn_with_epochs(
        client: Arc<dyn DaemonApi>,
        session_generation: Arc<AtomicU64>,
        cancel_epoch: Arc<AtomicU64>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let (result_tx, result_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let actor = tokio::spawn(dispatch(
            client,
            rx,
            result_tx,
            shutdown_rx,
            session_generation,
            cancel_epoch,
        ));
        Self {
            tx,
            result_rx,
            shutdown_tx,
            actor,
            stopped: false,
        }
    }

    pub(crate) fn send(&self, command: CommandEnvelope) -> Result<(), ()> {
        self.tx.send(command).map_err(|_| ())
    }

    pub(crate) fn try_result(&mut self) -> Option<CommandResult> {
        self.result_rx.try_recv().ok()
    }

    pub(crate) async fn result(&mut self) -> Option<CommandResult> {
        self.result_rx.recv().await
    }

    pub(crate) fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        let _ = self.shutdown_tx.send(true);
        self.actor.abort();
        self.stopped = true;
    }
}

impl Drop for CommandBus {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn dispatch(
    client: Arc<dyn DaemonApi>,
    mut commands: mpsc::UnboundedReceiver<CommandEnvelope>,
    results: mpsc::UnboundedSender<CommandResult>,
    shutdown: watch::Receiver<bool>,
    session_generation: Arc<AtomicU64>,
    cancel_epoch: Arc<AtomicU64>,
) {
    let worker = WorkerContext {
        client,
        results,
        shutdown,
        session_generation,
        cancel_epoch,
    };
    let mut shutdown = worker.shutdown.clone();
    let mut lanes: HashMap<Lane, LaneWorker> = HashMap::new();
    let mut workers: JoinSet<Option<(Lane, u64)>> = JoinSet::new();
    let mut next_lane_id = 0u64;
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            maybe = commands.recv() => {
                let Some(envelope) = maybe else { break };
                let lane = envelope.command.lane();
                if lane == Lane::Concurrent {
                    spawn_job(&mut workers, worker.clone(), envelope);
                    continue;
                }
                let mut sender = lanes.get(&lane).map(|worker| worker.tx.clone());
                if sender.as_ref().is_none_or(|tx| tx.is_closed()) {
                    let (tx, rx) = mpsc::unbounded_channel();
                    next_lane_id = next_lane_id.wrapping_add(1);
                    let lane_id = next_lane_id;
                    spawn_lane(
                        &mut workers,
                        worker.clone(),
                        rx,
                        lane.clone(),
                        lane_id,
                    );
                    lanes.insert(
                        lane.clone(),
                        LaneWorker {
                            id: lane_id,
                            tx: tx.clone(),
                        },
                    );
                    sender = Some(tx);
                }
                if let Some(tx) = sender
                    && tx.send(envelope).is_err()
                {
                    lanes.remove(&lane);
                }
            }
            joined = workers.join_next(), if !workers.is_empty() => {
                match joined {
                    Some(Ok(Some((lane, lane_id)))) => {
                        if lanes.get(&lane).is_some_and(|worker| worker.id == lane_id) {
                            lanes.remove(&lane);
                        }
                    }
                    Some(Ok(None)) => {}
                    Some(Err(_)) => {}
                    None => {}
                }
            }
        }
    }
    lanes.clear();
    workers.abort_all();
}

#[derive(Clone)]
struct WorkerContext {
    client: Arc<dyn DaemonApi>,
    results: mpsc::UnboundedSender<CommandResult>,
    shutdown: watch::Receiver<bool>,
    session_generation: Arc<AtomicU64>,
    cancel_epoch: Arc<AtomicU64>,
}

fn spawn_job(
    workers: &mut JoinSet<Option<(Lane, u64)>>,
    mut worker: WorkerContext,
    envelope: CommandEnvelope,
) {
    workers.spawn(async move {
        if envelope.session_generation < worker.session_generation.load(Ordering::Acquire)
            || (envelope.cancel_sensitive
                && envelope.cancel_epoch < worker.cancel_epoch.load(Ordering::Acquire))
        {
            return None;
        }
        let outcome = tokio::select! {
            changed = worker.shutdown.changed() => {
                let _ = changed;
                return None;
            }
            outcome = execute(worker.client, envelope.command) => outcome,
        };
        let _ = worker.results.send(CommandResult {
            request_id: envelope.request_id,
            session_generation: envelope.session_generation,
            key: envelope.key,
            outcome,
        });
        None
    });
}

fn spawn_lane(
    workers: &mut JoinSet<Option<(Lane, u64)>>,
    mut worker: WorkerContext,
    mut commands: mpsc::UnboundedReceiver<CommandEnvelope>,
    lane: Lane,
    lane_id: u64,
) {
    workers.spawn(async move {
        loop {
            let envelope = tokio::select! {
                changed = worker.shutdown.changed() => {
                    let _ = changed;
                    return Some((lane, lane_id));
                }
                received = tokio::time::timeout(LANE_IDLE_TIMEOUT, commands.recv()) => {
                    match received {
                        Ok(Some(envelope)) => envelope,
                        Ok(None) | Err(_) => return Some((lane, lane_id)),
                    }
                }
            };
            if envelope.session_generation < worker.session_generation.load(Ordering::Acquire)
                || (envelope.cancel_sensitive
                    && envelope.cancel_epoch < worker.cancel_epoch.load(Ordering::Acquire))
            {
                continue;
            }
            let outcome = tokio::select! {
                changed = worker.shutdown.changed() => {
                    let _ = changed;
                    return Some((lane, lane_id));
                }
                outcome = execute(worker.client.clone(), envelope.command) => outcome,
            };
            if worker
                .results
                .send(CommandResult {
                    request_id: envelope.request_id,
                    session_generation: envelope.session_generation,
                    key: envelope.key,
                    outcome,
                })
                .is_err()
            {
                return Some((lane, lane_id));
            }
        }
    });
}

async fn execute(client: Arc<dyn DaemonApi>, command: BackendCommand) -> CommandOutcome {
    match command {
        BackendCommand::Abort { session_id } => {
            CommandOutcome::Aborted(client.abort_session(&session_id).await)
        }
        BackendCommand::Chat {
            session_id,
            working_dir,
            text,
        } => {
            let (text, attachments) = crate::app::split_image_refs(&text, &working_dir);
            if text.trim().is_empty() && attachments.is_empty() {
                return CommandOutcome::ChatStarted {
                    result: Err("消息为空".into()),
                };
            }
            let ide_context =
                crate::ide_context::fetch_ide_context(&working_dir.to_string_lossy()).await;
            if let Some(ide) = ide_context {
                use wem_protocol::injection::ContextFragment as _;
                let _ = client
                    .update_context(
                        &session_id,
                        &wem_protocol::session::UserContext {
                            ide_context: Some(ide.render()),
                        },
                    )
                    .await;
            }
            let request_id = format!("cli-{}", uuid::Uuid::now_v7());
            // 忙时投递一律 steer：下一个 step 边界并入当前轮（模型本轮就看到），
            // 不干等整轮跑完——长任务期间用户的消息才「及时」。空闲时无影响
            let result = client
                .start_chat(
                    &session_id,
                    crate::daemon_api::StartChatRequest {
                        message: text,
                        request_id,
                        delivery: wem_protocol::session::DeliveryMode::Steer,
                        attachments,
                    },
                )
                .await;
            CommandOutcome::ChatStarted { result }
        }
        BackendCommand::SubAgentChat {
            session_id,
            agent_id,
            text,
        } => {
            let result = client
                .send_to_sub_agent(&session_id, &agent_id, &text)
                .await;
            CommandOutcome::SubAgentMessageSent { agent_id, result }
        }
        BackendCommand::Permission {
            session_id,
            approval_id,
            decision,
        } => {
            let label = match &decision {
                ApprovalDecision::AllowOnce => "✓ 已允许".to_string(),
                ApprovalDecision::AllowAlways { .. } => "✓ 已允许（始终）".to_string(),
                ApprovalDecision::Deny => "✗ 已拒绝".to_string(),
                ApprovalDecision::DenyAlways { .. } => "✗ 已拒绝（始终）".to_string(),
            };
            let result = client
                .resolve_permission(&session_id, &approval_id, &decision)
                .await;
            CommandOutcome::PermissionResolved {
                approval_id,
                label,
                result,
            }
        }
        BackendCommand::Question {
            session_id,
            answers,
        } => {
            let label = match &answers {
                Some(answers) => format!("✓ 已回答（{} 问）", answers.len()),
                None => "（放弃作答）".to_string(),
            };
            let result = client.resolve_question(&session_id, answers).await;
            CommandOutcome::QuestionResolved { label, result }
        }
        BackendCommand::LoadSession { session_id } => {
            let result = client.subscribe_session(&session_id).await.map(Box::new);
            CommandOutcome::SessionLoaded { session_id, result }
        }
        BackendCommand::CreateSession { request } => {
            CommandOutcome::SessionCreated(client.create_session(Some(request)).await)
        }
        BackendCommand::DestroySession { session_id } => {
            let result = client.destroy_session(&session_id).await;
            CommandOutcome::SessionDestroyed { session_id, result }
        }
        BackendCommand::ListSessions { workspace } => {
            let result = client.list_session_summaries(workspace.as_deref()).await;
            CommandOutcome::SessionsListed { workspace, result }
        }
        BackendCommand::SetModel { session_id, model } => {
            let result = client.set_session_model(&session_id, &model).await;
            CommandOutcome::ModelSet { model, result }
        }
        BackendCommand::SetDefaultModel { model } => {
            let payload = serde_json::json!({ "default_model": model });
            let result = client.write_agent_settings(&payload).await;
            CommandOutcome::DefaultModelSet { model, result }
        }
        BackendCommand::Dequeue { session_id, ids } => {
            let mut texts = Vec::new();
            for id in ids {
                if let Ok(text) = client.dequeue_input(&session_id, &id).await {
                    texts.push(text);
                }
            }
            CommandOutcome::QueueRecovered(texts)
        }
        BackendCommand::Clear { session_id } => {
            CommandOutcome::SessionCleared(client.clear_session(&session_id).await)
        }
        BackendCommand::Search { session_id, query } => {
            let result = client.search_history(&session_id, &query).await;
            CommandOutcome::HistorySearched { query, result }
        }
        BackendCommand::RewindPoints { session_id } => {
            CommandOutcome::RewindPointsLoaded(client.list_rewind_points(&session_id).await)
        }
        BackendCommand::Rewind {
            session_id,
            point_id,
        } => CommandOutcome::RewindApplied(
            client
                .rewind_conversation(&session_id, &point_id, "tui rewind")
                .await,
        ),
        BackendCommand::Stats => CommandOutcome::StatsLoaded(client.stats().await),
        BackendCommand::Permissions { session_id } => {
            CommandOutcome::PermissionsLoaded(client.list_permissions(&session_id).await)
        }
        BackendCommand::Compact { session_id } => {
            CommandOutcome::CompactionFinished(client.compact(&session_id).await)
        }
        BackendCommand::Diff { working_dir } => {
            let out = tokio::task::spawn_blocking(move || {
                let stat = std::process::Command::new("git")
                    .args(["diff", "--stat", "HEAD"])
                    .current_dir(&working_dir)
                    .output()
                    .ok()?;
                let untracked = std::process::Command::new("git")
                    .args(["status", "--porcelain"])
                    .current_dir(&working_dir)
                    .output()
                    .ok()?;
                let stat_s = String::from_utf8_lossy(&stat.stdout).trim().to_string();
                let untracked_s = String::from_utf8_lossy(&untracked.stdout)
                    .lines()
                    .filter(|line| line.starts_with("??"))
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    );
                let mut parts = Vec::new();
                if !stat_s.is_empty() {
                    parts.push(stat_s);
                }
                if !untracked_s.is_empty() {
                    parts.push(format!(
                        "untracked:
{untracked_s}"
                    ));
                }
                (!parts.is_empty()).then(|| {
                    parts.join(
                        "
",
                    )
                })
            })
            .await
            .unwrap_or(None);
            CommandOutcome::DiffFinished(out)
        }
        BackendCommand::ReadAgentConfig => {
            CommandOutcome::AgentConfigLoaded(client.read_agent_settings().await)
        }
        BackendCommand::WriteAgentConfig {
            session_id,
            agent,
            old_default,
        } => {
            let write = client.write_agent_settings(&agent).await;
            if write.is_err() {
                return CommandOutcome::ConfigSaved {
                    write,
                    refreshed: None,
                    models: None,
                    switched: None,
                };
            }
            let refreshed = client.read_agent_settings().await.ok();
            let models = client.list_models().await.ok();
            let new_default = refreshed
                .as_ref()
                .and_then(|agent| agent.get("default_model"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let switched = if !session_id.is_empty()
                && old_default != new_default
                && !new_default.is_empty()
                && models
                    .as_ref()
                    .is_some_and(|models| models.iter().any(|model| model == &new_default))
            {
                Some((
                    new_default.clone(),
                    client.set_session_model(&session_id, &new_default).await,
                ))
            } else {
                None
            };
            CommandOutcome::ConfigSaved {
                write,
                refreshed,
                models,
                switched,
            }
        }
        BackendCommand::ProviderModels { provider } => {
            CommandOutcome::ProviderModelsLoaded(client.list_provider_models(&provider).await)
        }
        BackendCommand::AgentArchive {
            session_id,
            agent_id,
        } => {
            let result = client
                .agent_history(&session_id, &agent_id, None, 200)
                .await;
            CommandOutcome::AgentArchiveLoaded { agent_id, result }
        }
        BackendCommand::ContextSnapshot {
            session_id,
            agent_id,
        } => CommandOutcome::ContextSnapshotLoaded(
            client.context_snapshot(&session_id, &agent_id).await,
        ),
        BackendCommand::TaskOutput {
            session_id,
            task_id,
            offset,
        } => {
            let result = client.task_output(&session_id, &task_id, offset).await;
            CommandOutcome::TaskOutputLoaded { task_id, result }
        }
        BackendCommand::StopObserved { session_id, target } => {
            let result = match &target {
                ObserveTarget::Sub(agent_id) => client
                    .cancel_agent(&session_id, agent_id)
                    .await
                    .map(|()| StopResult::SubAgentCancelled),
                ObserveTarget::Task(task_id) => client
                    .terminate_task(&session_id, task_id)
                    .await
                    .map(StopResult::TaskStopped),
                ObserveTarget::Main => Ok(StopResult::TaskStopped(false)),
            };
            CommandOutcome::StopFinished { target, result }
        }
    }
}

fn observe_target_key(target: &ObserveTarget) -> String {
    match target {
        ObserveTarget::Main => "main".into(),
        ObserveTarget::Sub(id) => format!("sub:{id}"),
        ObserveTarget::Task(id) => format!("task:{id}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_flight_result_is_not_rejected_by_latest_tracking() {
        let mut state = AsyncState::default();
        assert!(state.enqueue(BackendCommand::Question {
            session_id: "s1".into(),
            answers: Some(Vec::new()),
        }));
        let envelope = state.outbox.pop().expect("question command");
        let result = CommandResult {
            request_id: envelope.request_id,
            session_generation: envelope.session_generation,
            key: envelope.key,
            outcome: CommandOutcome::QuestionResolved {
                label: "answered".into(),
                result: Ok(()),
            },
        };

        assert!(state.finish(&result));
        assert!(state.in_flight.is_empty());
    }

    #[test]
    fn latest_policy_rejects_an_older_result() {
        let mut state = AsyncState::default();
        assert!(state.enqueue(BackendCommand::LoadSession {
            session_id: "s1".into(),
        }));
        let old = state.outbox.pop().expect("old load");
        assert!(state.enqueue(BackendCommand::LoadSession {
            session_id: "s2".into(),
        }));
        let new = state.outbox.pop().expect("new load");
        let result = |envelope: CommandEnvelope| CommandResult {
            request_id: envelope.request_id,
            session_generation: envelope.session_generation,
            key: envelope.key,
            outcome: CommandOutcome::SessionLoaded {
                session_id: "s2".into(),
                result: Err("not used".into()),
            },
        };

        assert!(!state.finish(&result(old)));
        assert!(state.finish(&result(new)));
    }

    /// 重订阅不应把已显示的 ctx% 冲成 0：同会话（断线恢复 / 事件滞后重取）
    /// 保留本地用量；只有切会话才清空。快照缺用量（全 0）时一律不回填
    #[tokio::test]
    async fn resync_keeps_usage_while_session_switch_resets() {
        let mut app = crate::test_support::test_app().await;
        app.env.context_used = 50_000;
        app.env.context_max = 200_000;

        // 同会话 + 快照无用量：本地保留（中断后重取快照的路径）
        app.restore_usage_after_load(false, Default::default());
        assert_eq!(app.env.context_used, 50_000);
        assert_eq!(app.env.context_max, 200_000);

        // 同会话 + 快照有新观测：按快照刷新
        app.restore_usage_after_load(
            false,
            wem_protocol::session::AgentUsageSnapshot {
                context_used: 60_000,
                context_max: 200_000,
                ..Default::default()
            },
        );
        assert_eq!(app.env.context_used, 60_000);

        // 切会话：清空；快照也空 → 显示新会话的空状态
        app.restore_usage_after_load(true, Default::default());
        assert_eq!(app.env.context_used, 0);
    }
}
