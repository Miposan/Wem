//! 发给后台的命令与结果的契约：命令怎么分车道、怎么去重、结果长什么样。

use std::path::PathBuf;

use wem_protocol::wire::agent::event::QuestionReply;
use wem_protocol::wire::agent::permission::ApprovalDecision;
use wem_protocol::wire::agent::rewind::RewindPoint;
use wem_protocol::wire::agent::session::{CreateSessionRequest, SessionSnapshot, SessionSummary};
use wem_protocol::wire::agent::snapshot::{AgentHistoryPage, TaskOutputResult};
use wem_protocol::wire::agent::stats::StatsSnapshot;

use crate::app::ObserveTarget;
use crate::daemon_api::SessionLoadError;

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
    Load,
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
    ReadAgentConfig,
    ReadMcpFailures,
    ProviderModels,
    WriteAgentConfig,
    AgentArchive(String, String),
    OlderHistory(String, String),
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
        reply: QuestionReply,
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
        folder: Option<String>,
    },
    SetModel {
        session_id: String,
        /// 目标 agent：None = 主 agent；Some = 观察中的子 agent
        agent_id: Option<String>,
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
    ReadMcpFailures,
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
    /// 向前翻页：要本会话主 agent 更早一页的历史（cursor 来自上一次的 next_cursor）
    OlderHistory {
        session_id: String,
        agent_id: String,
        cursor: String,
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
    pub(super) fn lane(&self) -> Lane {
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
            | Self::ReadMcpFailures
            | Self::AgentArchive { .. }
            | Self::OlderHistory { .. }
            | Self::ContextSnapshot { .. }
            | Self::StopObserved { .. } => Lane::Concurrent,
        }
    }

    pub(super) fn request_key(&self) -> Option<RequestKey> {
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
            Self::LoadSession { .. } => Some(RequestKey::Load),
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
            Self::ReadAgentConfig => Some(RequestKey::ReadAgentConfig),
            Self::ReadMcpFailures => Some(RequestKey::ReadMcpFailures),
            Self::WriteAgentConfig { .. } => Some(RequestKey::WriteAgentConfig),
            Self::ProviderModels { .. } => Some(RequestKey::ProviderModels),
            Self::AgentArchive {
                session_id,
                agent_id,
            } => Some(RequestKey::AgentArchive(
                session_id.clone(),
                agent_id.clone(),
            )),
            Self::OlderHistory {
                session_id,
                agent_id,
                ..
            } => Some(RequestKey::OlderHistory(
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

    pub(super) fn cancel_sensitive(&self) -> bool {
        matches!(
            self,
            Self::Chat { .. }
                | Self::SubAgentChat { .. }
                | Self::Permission { .. }
                | Self::Question { .. }
        )
    }

    /// 该命令是否属于「当前会话现场」。切换会话后，旧现场的命令必须作废；
    /// 打开会话、建/列/删会话等导航与全局命令有自己的目标，不属于旧现场。
    pub(super) fn session_generation_sensitive(&self) -> bool {
        !matches!(
            self,
            Self::LoadSession { .. }
                | Self::CreateSession { .. }
                | Self::DestroySession { .. }
                | Self::ListSessions { .. }
                | Self::Stats
                | Self::Diff { .. }
                | Self::SetDefaultModel { .. }
                | Self::ReadAgentConfig
                | Self::ReadMcpFailures
                | Self::ProviderModels { .. }
        )
    }

    pub(super) fn policy(&self) -> RequestPolicy {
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
            | Self::ReadMcpFailures
            | Self::ProviderModels { .. }
            | Self::AgentArchive { .. }
            | Self::OlderHistory { .. }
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
    pub(super) request_id: u64,
    pub(super) session_generation: u64,
    pub(super) key: Option<RequestKey>,
    pub(super) outcome: CommandOutcome,
}

pub(crate) enum CommandOutcome {
    Aborted(Result<(), String>),
    ChatStarted(Result<(), String>),
    SubAgentMessageSent {
        agent_id: String,
        /// 原文：发送成功后立刻回显进该子 agent 的观察视图——
        /// 队列事件不投影成对话（那是编排事件），不回显就等于「发了但看不见」
        text: String,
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
        result: Result<Box<SessionSnapshot>, SessionLoadError>,
    },
    SessionCreated(Result<String, String>),
    SessionDestroyed {
        session_id: String,
        result: Result<(), String>,
    },
    SessionsListed {
        folder: Option<String>,
        result: Result<Vec<SessionSummary>, String>,
    },
    ModelSet {
        /// 目标 agent（None = 主 agent）；回执按它点名，不说「切了」却不说给谁
        agent_id: Option<String>,
        model: String,
        result: Result<(), String>,
    },
    DefaultModelSet {
        model: String,
        result: Result<(), String>,
    },
    /// 撤回排队输入的逐条结果（id → 取回的文本 / 失败原因）。只有成功的
    /// 条目才从本地排队区摘除——失败的原样留着，用户还能再试
    QueueReclaimed(Vec<(String, Result<String, String>)>),
    SessionCleared(Result<(), String>),
    HistorySearched {
        query: String,
        result: Result<Vec<String>, String>,
    },
    RewindPointsLoaded(Result<Vec<RewindPoint>, String>),
    RewindApplied(Result<(), String>),
    StatsLoaded(Result<StatsSnapshot, String>),
    PermissionsLoaded(Result<wem_protocol::wire::agent::permission::PermissionSnapshot, String>),
    CompactionFinished(Result<(), String>),
    DiffFinished(Option<String>),
    AgentConfigLoaded(Result<serde_json::Value, String>),
    /// agent.mcp.status：没连上的 MCP server → 原因
    McpFailuresLoaded(Result<std::collections::HashMap<String, String>, String>),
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
    OlderHistoryLoaded(Result<AgentHistoryPage, String>),
    ContextSnapshotLoaded(Result<wem_protocol::wire::agent::context::ContextSnapshot, String>),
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
    /// 终止了运行中的任务
    TaskTerminated,
    /// 任务已自行结束（terminate_task 的幂等空操作）
    TaskAlreadySettled,
}

fn observe_target_key(target: &ObserveTarget) -> String {
    match target {
        ObserveTarget::Main => "main".into(),
        ObserveTarget::Sub(id) => format!("sub:{id}"),
        ObserveTarget::Task(id) => format!("task:{id}"),
    }
}
