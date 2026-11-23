//! Room 协议 — 会话（群聊式任务容器）的客户端↔服务端契约
//!
//! Session 是围绕一个任务/话题的共享工作空间：用户、唯一主 agent 及其
//! 子 agent 共享会话归属；每个 Agent 维护自己的事件流。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::event::{AgentEvent, AgentRunState, UserQuestion};
use crate::message::Message;
use crate::permission::{DecisionReason, RuleUpdate};

/// 主 Agent 的持久键前缀。会话内逻辑 id 仍是 `main`。
pub const MAIN_AGENT_KEY_PREFIX: &str = "main-";
pub const MAIN_AGENT_ID: &str = "main";

/// 会话 id 对应的主 Agent 持久键。
pub fn main_agent_key(session_id: &str) -> String {
    format!("{MAIN_AGENT_KEY_PREFIX}{session_id}")
}

/// agent 角色：一个会话恒有一个 Main（唯一收用户输入、能派发），
/// Sub 由 Main 派发且不能再派（树状不生图，Sub 数值上不会再出现第三态）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Main,
    Sub,
}

/// Agent 配置（描述「干活的人」的能力：模型/工具/工作目录）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct AgentConfig {
    pub model: String,
    pub temperature: f32,
    /// 工具白名单：**运行时配置，不落盘**。
    ///
    /// 一旦持久化，会话就会携带创建当时的工具集快照，工具改名后旧名在集合
    /// 求交时被静默剔除，子 agent 继承到残缺名单（实测：八个子 agent 里五个
    /// 拿不到 read_file，被迫绕过读前守卫）。子 agent 的收窄改由 spawn 参数
    /// 在运行时给出；会话行里的旧值反序列化时直接忽略，工具面永远按当前
    /// 注册表算
    #[serde(skip)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub system_prompt_override: Option<String>,
    #[ts(type = "string")]
    pub working_dir: PathBuf,
    /// 上下文策略（None = 用全局默认）
    #[serde(default)]
    pub context_policy: Option<crate::context::ContextPolicy>,
    /// 全局助手会话（桌面端 ✦ 入口）：workspace 归 NULL、working_dir 落
    /// ~/.wem/workspace。随 agent_joined 事件持久化，resume 自动恢复。
    #[serde(default)]
    pub is_global: bool,
    /// 会话级思考档位（三级配置最细一级：会话 > provider > 全局）。
    /// "off"/"low"/"medium"/"high"；None = 沿用 ProviderConfig 的端点默认值。
    /// 随 agent_joined 事件持久化（会话恢复不掉档）。
    #[serde(default)]
    pub thinking: Option<String>,
    /// 容灾备选模型（主模型重试耗尽后切它重试一次；取消会话级创建设置）
    #[serde(default)]
    pub fallback_model: Option<String>,
    /// 单次 Run 的 input+output 累计硬上限；上下文窗口额度由全局角色配置控制。
    #[serde(default)]
    #[ts(type = "number | null")]
    pub budget_tokens: Option<u64>,
    /// 已启用的可选来源 id。核心来源不需要列出；空列表表示仅使用核心能力。
    #[serde(default)]
    pub enabled_sources: Vec<String>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            temperature: 0.3,
            allowed_tools: vec![],
            system_prompt_override: None,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            context_policy: None,
            is_global: false,
            thinking: None,
            fallback_model: None,
            budget_tokens: None,
            enabled_sources: Vec::new(),
        }
    }
}

/// 历史会话摘要（列表 / 恢复用）
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    #[ts(type = "number")]
    pub message_count: u64,
    /// 工作空间路径（None = 全局 session）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// 排队等待投递的一条输入。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct QueuedInput {
    pub id: String,
    pub text: String,
    /// "next_step" 或 "next_turn"
    pub timing: String,
}

/// 一轮 Run 的终态类别。它记录事实，不进入模型上下文。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Completed,
    Cancelled,
    Failed,
}

/// 写入对话日志的 Run 终态事实。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RunEnded {
    pub outcome: RunOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub at: String,
}

/// 等待用户审批的完整快照。协议层不携带 oneshot 回执通道。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PendingApprovalSnapshot {
    pub approval_id: String,
    pub tool_name: String,
    pub args: serde_json::Value,
    pub message: String,
    pub reason: DecisionReason,
    #[serde(default)]
    pub suggestions: Vec<RuleUpdate>,
}

/// 等待用户回答的完整快照。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PendingQuestionSnapshot {
    pub questions: Vec<UserQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub auto_resolution_ms: Option<u64>,
}

/// 客户端可显示的一条历史事实。压缩摘要仍保留边界语义，清空/回退/终态
/// 不会被折叠成普通消息。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentHistoryEntry {
    Message {
        #[ts(type = "number")]
        seq: i64,
        message: Message,
    },
    CompactBoundary {
        #[ts(type = "number")]
        seq: i64,
        summary: Message,
        /// 压缩取代到哪一条为止（seq）：之后的原始消息（未参与压缩的尾部 + 新增）
        /// 自然续上，不复制内容
        #[ts(type = "number")]
        replaced_through_seq: i64,
    },
    Cleared {
        #[ts(type = "number")]
        seq: i64,
    },
    Rewound {
        #[ts(type = "number")]
        seq: i64,
        #[ts(type = "number")]
        target_seq: i64,
        reason: String,
    },
    RunEnded {
        #[ts(type = "number")]
        seq: i64,
        run: RunEnded,
    },
}

/// 单页 UI 历史。cursor 是内核生成的不透明偏移，客户端只原样带回。
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct AgentHistoryPage {
    pub entries: Vec<AgentHistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// 当前 Agent 的完整可恢复状态。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentSnapshot {
    pub session_id: String,
    pub agent_id: String,
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub name: String,
    pub summary: String,
    /// 这个成员的运行状态；None = 休眠（运行时已释放，无状态可读）。
    /// 客户端据此判断「能不能直接派活」：`is_some()` 即可以，`None` 要先唤醒
    pub run_state: Option<AgentRunState>,
    pub config: AgentConfig,
    pub history: AgentHistoryPage,
    pub stream_epoch: String,
    #[ts(type = "number")]
    pub last_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_approval: Option<PendingApprovalSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_question: Option<PendingQuestionSnapshot>,
    pub usage: AgentUsageSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<RunEnded>,
}

/// Agent 当前窗口占用。真实 token 未知时使用 ContextManager 的估算值。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, TS)]
pub struct AgentUsageSnapshot {
    pub input_tokens: u32,
    pub output_tokens: u32,
    #[serde(default)]
    #[ts(type = "number")]
    pub cached_input_tokens: u32,
    #[serde(default)]
    #[ts(type = "number")]
    pub cache_creation_input_tokens: u32,
    pub context_used: u32,
    pub context_max: u32,
}

/// A task-output read. `has_output=false` means the observer should keep its
/// empty-state view instead of appending a placeholder to the output stream.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TaskOutputResult {
    pub output: String,
    pub has_output: bool,
}

/// 显式 Agent 订阅事件。seq 只在同一 epoch 内单调。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentStreamEvent {
    pub session_id: String,
    pub agent_id: String,
    pub epoch: String,
    #[ts(type = "number")]
    pub seq: u64,
    pub event: AgentEvent,
}

/// Session 元数据订阅的变化通知。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionMetadataNotification {
    pub session_id: String,
    pub roster: SessionRoster,
    pub queued_inputs: Vec<QueuedInput>,
    #[ts(type = "number")]
    pub tools_generation: u64,
}

/// 插件的稳定标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
pub struct PluginId(String);

impl PluginId {
    pub fn from_key(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn builtin(name: impl Into<String>) -> Self {
        Self(format!("builtin:{}", name.into()))
    }

    pub fn mcp(server: impl Into<String>) -> Self {
        Self(format!("mcp:{}", server.into()))
    }

    pub fn plugin(id: impl Into<String>) -> Self {
        Self(format!("plugin:{}", id.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for PluginId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 插件对模型、客户端或宿主可见。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginOperationVisibility {
    Model,
    Client,
    Internal,
}

/// 插件 operation 的并发声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "key", rename_all = "snake_case")]
pub enum PluginConcurrency {
    Safe,
    Exclusive,
    Resource(String),
}

/// 一个插件 operation 的模型/客户端可见规格。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginOperationSpec {
    pub name: String,
    pub overview: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub usage: String,
    pub visibility: PluginOperationVisibility,
    pub concurrency: PluginConcurrency,
}

/// 插件的静态清单。插件自己负责领域状态，宿主只管理实例和 operation 面。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginManifest {
    pub protocol_version: u32,
    pub id: PluginId,
    pub version: String,
    pub title: String,
    pub overview: String,
    pub operations: Vec<PluginOperationSpec>,
}

/// 插件实例的通用存活状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    Running,
    Stopped,
    Failed,
}

/// operation 的统一完成结果，工具适配器再投影为 ToolResult。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginResult {
    pub content: String,
    pub outcome: PluginResultOutcome,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginResultOutcome {
    Ok,
    Error,
    Denied,
    Cancelled,
}

/// operation 接受异步执行时返回的句柄。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginInvocationHandle {
    pub app_id: PluginId,
    pub operation: String,
    pub invocation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginInvokeOutcome {
    Completed { result: PluginResult },
    Accepted { handle: PluginInvocationHandle },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginEvent {
    StateChanged {
        state: PluginState,
    },
    Progress {
        invocation_id: String,
        message: String,
        current: Option<u64>,
        total: Option<u64>,
    },
    Output {
        invocation_id: String,
        text: String,
    },
    Notification {
        invocation_id: Option<String>,
        text: String,
    },
    Completed {
        invocation_id: String,
        result: PluginResult,
    },
    Failed {
        invocation_id: Option<String>,
        message: String,
    },
}

/// 回退点对应的消息边界。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RewindPointKind {
    UserMessage,
    AssistantMessage,
}

/// 一个可用的对话回退点。
///
/// `id` 由内核生成，客户端只展示 `label` 并把 `id` 原样带回。当前版本的
/// id 可以映射到线性事件序号；未来若引入树节点，id 的编码可以更换，
/// 客户端交互不需要跟着改。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RewindPoint {
    pub id: String,
    pub kind: RewindPointKind,
    pub created_at: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_point: Option<String>,
    #[serde(default)]
    pub files: Vec<String>,
}

/// `session.rewind_points` 的响应。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RewindPointsResponse {
    pub points: Vec<RewindPoint>,
}

/// 会话的完整读模型：内容、成员、队列和等待用户处理的交互。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionSnapshot {
    pub session_id: String,
    pub workspace: Option<String>,
    pub roster: SessionRoster,
    pub queued_inputs: Vec<QueuedInput>,
    #[ts(type = "number")]
    pub tools_generation: u64,
    pub main_agent: AgentSnapshot,
}

/// 创建会话的请求（客户端发给服务端，可选字段覆盖默认 AgentConfig）
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct CreateSessionRequest {
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub system_prompt: Option<String>,
    pub working_dir: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
    /// true = 全局助手会话（workspace 归 NULL；working_dir 由 daemon 填
    /// ~/.wem/workspace，请求方不用传）
    #[serde(default)]
    pub global: Option<bool>,
    /// 思考档位（"off"/"low"/"medium"/"high"；空串或缺失 = 端点默认）
    #[serde(default)]
    pub thinking: Option<String>,
    /// 创建时显式启用的可选来源
    #[serde(default)]
    pub enabled_sources: Option<Vec<String>>,
}

impl From<CreateSessionRequest> for AgentConfig {
    fn from(r: CreateSessionRequest) -> Self {
        let mut c = AgentConfig::default();
        if let Some(m) = r.model {
            c.model = m;
        }
        if let Some(t) = r.temperature {
            c.temperature = t;
        }
        if let Some(p) = r.system_prompt {
            c.system_prompt_override = if p.is_empty() { None } else { Some(p) };
        }
        if let Some(d) = r.working_dir {
            c.working_dir = PathBuf::from(d);
        }
        if let Some(t) = r.allowed_tools {
            c.allowed_tools = t;
        }
        if r.global.unwrap_or(false) {
            c.is_global = true;
        }
        if let Some(t) = r.thinking {
            c.thinking = if t.is_empty() { None } else { Some(t) };
        }
        if let Some(sources) = r.enabled_sources {
            c.enabled_sources = sources;
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::{InboundSource, RewindPoint, RewindPointKind};

    /// 任务进度是过程信息：不唤醒空闲 agent（否则后台任务自己把自己叫醒，
    /// 又装回了自激循环），也不进对话流（人类不想读机器心跳）。
    /// 它仍在排队、仍按优先级让位给用户输入——内容不丢，只是不主动叫人
    #[test]
    fn task_progress_never_wakes_and_stays_out_of_chat() {
        let source = InboundSource::TaskProgress { id: "bg-1".into() };
        assert!(!source.wakes());
        assert!(!source.shown_in_chat());
        assert_eq!(source.priority(), 2);
        assert_eq!(source.label(), "[task bg-1 progress]");
        let (kind, sender) = source.identity();
        assert_eq!(kind, crate::message::MessageKind::Notice);
        assert_eq!(sender.as_str(), "task-progress:bg-1");

        // 对照组：完成通知必须能叫醒人，否则「任务跑完了没人管」
        let done = InboundSource::Task { id: "bg-1".into() };
        assert!(done.wakes());
    }

    #[test]
    fn rewind_point_hides_storage_sequence() {
        let point = RewindPoint {
            id: "seq-12".into(),
            kind: RewindPointKind::UserMessage,
            created_at: "2026-10-30T10:30:00Z".into(),
            label: "用户：继续".into(),
            snapshot_point: None,
            files: Vec::new(),
        };
        let json = serde_json::to_string(&point).unwrap();
        assert!(json.contains("\"id\":\"seq-12\""));
        assert!(!json.contains("target_seq"), "客户端协议不暴露线性序号");
    }

    #[test]
    fn main_agent_key_is_derived_from_session_id() {
        assert_eq!(super::main_agent_key("session-1"), "main-session-1");
    }
}

/// 前端传递的用户当前状态，注入到 system prompt
#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
pub struct UserContext {
    /// IDE 集成上下文（客户端采集的原始终端/编辑器状态文本，进环境层）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ide_context: Option<String>,
}

/// 消息投递模式（忙时生效；会话空闲时两种都直接开工）。
/// 语义：两档投递时机
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    /// 下一个 step：模型本轮就看到（即时纠正「别动测试文件」这类）
    Steer,
    /// 下一个 loop：run 终止判定时续跑（缺省——「干完顺手把文档也更新了」）
    #[default]
    FollowUp,
}

/// 入站消息的来源。
///
/// 队列里混着用户输入、子 agent 汇报、任务完成通知、定时唤醒与系统提示——
/// 来源是**结构化属性**（不靠文本前缀猜）：模型侧据此打来源标记，
/// 客户端据此选渲染样式，队列据此排优先级。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InboundSource {
    /// 用户输入（唯一可撤回、可编辑的来源）
    User,
    /// 后台任务完成 / 失败
    Task { id: String },
    /// 后台任务的周期进度（只在有新增输出时报；不唤醒空闲 agent）
    TaskProgress { id: String },
    /// 子 agent 交回主 agent 的汇报
    SubAgent { id: String, name: String },
    /// 定时唤醒（agent 自己设的提醒）
    Timer,
    /// 系统提示（hook、错误、环境变化）
    System,
}

impl InboundSource {
    /// 队列内排序权重：越小越先被消费。
    ///
    /// 任务完成与定时唤醒排最前——它们是模型正在等的「答案」，越早进上下文
    /// 越好；用户输入其次（同一边界内才比先后，抢占不存在）；子 agent 汇报
    /// 再次，系统提示最后。
    pub fn priority(&self) -> u8 {
        match self {
            Self::Task { .. } | Self::Timer => 0,
            Self::User => 1,
            // 进度是过程信息：排在用户输入之后——它不该把人的话挤到后面
            Self::TaskProgress { .. } => 2,
            Self::SubAgent { .. } => 3,
            Self::System => 4,
        }
    }

    /// 是否在对话流里显示。机器事件（任务完成、定时唤醒）人类不想读——
    /// 它们进上下文但不进界面；用户输入与子 agent 汇报照常显示
    pub fn shown_in_chat(&self) -> bool {
        matches!(self, Self::User | Self::SubAgent { .. } | Self::System)
    }

    /// 该来源能否唤醒空闲 agent。
    ///
    /// 完成通知、子 agent 汇报、定时器都是「有人在等的答案」，可以叫醒；
    /// 进度报告只是过程——每次都叫醒等于把自激循环重新装回去
    pub fn wakes(&self) -> bool {
        !matches!(self, Self::TaskProgress { .. })
    }

    /// 模型可见的来源前缀。注入文本统一以它打头——模型据此区分
    /// 「用户说的」与「机器报的」，不用从文案里猜
    pub fn label(&self) -> String {
        match self {
            Self::User => String::new(),
            Self::Task { id } => format!("[task {id}]"),
            Self::TaskProgress { id } => format!("[task {id} progress]"),
            Self::SubAgent { name, .. } => format!("[sub agent {name}]"),
            Self::Timer => "[timer]".to_string(),
            Self::System => "[system]".to_string(),
        }
    }

    /// 消息身份（进历史后仍可辨来源）：消息类别 + 发送者
    pub fn identity(&self) -> (crate::message::MessageKind, crate::message::MessageSender) {
        use crate::message::{MessageKind, MessageSender};
        match self {
            Self::User => (MessageKind::User, MessageSender::agent(MAIN_AGENT_ID)),
            Self::Task { id } => (
                MessageKind::Notice,
                MessageSender::new(format!("task:{id}")),
            ),
            Self::TaskProgress { id } => (
                MessageKind::Notice,
                MessageSender::new(format!("task-progress:{id}")),
            ),
            Self::SubAgent { id, .. } => (MessageKind::SubAgent, MessageSender::agent(id)),
            Self::Timer => (MessageKind::Notice, MessageSender::new("timer")),
            Self::System => (MessageKind::Notice, MessageSender::new("system")),
        }
    }
}

// ─── 会话全景（名下执行单元）────────────────────────────────────

/// 单个执行单元的登记条目（主 agent / Sub agent / 后台 bash 通用）
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RosterEntry {
    pub id: String,
    /// 拥有这条记录的 agent；主/子 agent 行是自身，任务行是发起者
    #[serde(default)]
    pub agent_id: Option<String>,
    /// 用户可见的名字（子 agent 由主 agent 派发时命名；主 agent / 后台任务为空）。
    /// 展示优先用它，空则回退 summary。旧客户端缺省为空
    #[serde(default)]
    pub name: String,
    /// 用户可见摘要（主 agent = 状态描述；Sub = 任务摘要；bash = 命令串）
    pub summary: String,
    /// 状态字串（主 agent 用 AgentRunState 序列化名；bash 用登记状态列）
    pub status: String,
    /// agent 行实际生效的模型名（空串落全局默认已在内核收敛，客户端拿到的
    /// 就是真实模型名）。任务行留空——后台命令不跑模型
    #[serde(default)]
    pub model: String,
    /// 该 agent 名下仍在跑的后台任务数。「空闲」与「空闲但还在等后台任务」
    /// 是两种状态：后者不该被休眠掉，界面上也该看得出来。
    /// 只用一个计数表达，不再造第二个状态字段——语义交给读取方
    #[serde(default)]
    pub running_tasks: u32,
}

/// 执行单元的占用态：runtime 状态之外，还要说清「是不是在等后台任务」。
///
/// 三态是派生的，不存第二份字段（`RosterEntry::running_tasks` 是唯一数据源）：
/// 休眠扫描据此判断「能不能休眠」——空闲待任务的单元休眠会销毁 runtime，
/// 而它名下的任务完成通知还要送回来
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentOccupancy {
    /// 有轮次在跑
    Running,
    /// 空闲，但名下还有 n 个后台任务在跑
    IdleWithTasks(u32),
    /// 真空闲
    Idle,
}

impl RosterEntry {
    /// 由状态字串与任务计数派生占用态。
    /// hibernated / releasing 等终态不算「空闲待唤醒」，一律按 Idle 之外的
    /// 原样状态表达（调用方要判断是否可休眠时，先看 status 是否 idle）
    pub fn occupancy(&self) -> AgentOccupancy {
        match (self.status.as_str(), self.running_tasks) {
            ("idle", 0) => AgentOccupancy::Idle,
            ("idle", n) => AgentOccupancy::IdleWithTasks(n),
            _ => AgentOccupancy::Running,
        }
    }
}

#[cfg(test)]
mod occupancy_tests {
    use super::*;

    fn entry(status: &str, running_tasks: u32) -> RosterEntry {
        RosterEntry {
            id: "main".into(),
            agent_id: Some("main".into()),
            name: String::new(),
            summary: String::new(),
            status: status.into(),
            model: String::new(),
            running_tasks,
        }
    }

    /// 三态派生：空闲且无任务 = Idle；空闲但有任务 = IdleWithTasks（不得被休眠）；
    /// 其余状态（running / hibernated / releasing）不归入这两种空闲态
    #[test]
    fn occupancy_distinguishes_idle_from_idle_with_tasks() {
        assert_eq!(entry("idle", 0).occupancy(), AgentOccupancy::Idle);
        assert_eq!(
            entry("idle", 2).occupancy(),
            AgentOccupancy::IdleWithTasks(2)
        );
        assert_eq!(entry("running", 0).occupancy(), AgentOccupancy::Running);
        assert_eq!(entry("hibernated", 0).occupancy(), AgentOccupancy::Running);
    }
}

/// 会话名下执行单元的一览（进程表视图；客户端执行单元条的数据源）。
/// 主 agent 与 Sub 由内核内存侧产出，后台 bash 由登记表补齐
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionRoster {
    pub main_agent: RosterEntry,
    /// fork 出生 / 派发出生的 Sub agent
    pub sub_agents: Vec<RosterEntry>,
    /// 后台 bash（登记表行投影）
    /// 会话的长任务（后台命令；子 agent 在 sub_agents）
    pub tasks: Vec<RosterEntry>,
}
