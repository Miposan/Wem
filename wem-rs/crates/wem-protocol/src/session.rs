//! Room 协议 — 会话（群聊式任务容器）的客户端↔服务端契约
//!
//! Session 是围绕一个任务/话题的共享工作空间：用户、唯一主 agent 及其
//! 子 agent 共享会话归属；每个 Agent 维护自己的事件流。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::message::Message;

/// 主 Agent 的持久键前缀。会话内逻辑 id 仍是 `main`。
pub const MAIN_AGENT_KEY_PREFIX: &str = "main-";

/// 会话 id 对应的主 Agent 持久键。
pub fn main_agent_key(session_id: &str) -> String {
    format!("{MAIN_AGENT_KEY_PREFIX}{session_id}")
}

/// agent 角色：一个会话恒有一个 Main（唯一收用户输入、能派发），
/// Sub 由 Main 派发且不能再派（树状不生图，Sub 数值上不会再出现第三态）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Main,
    Sub,
}

/// Agent 配置（描述「干活的人」的能力：模型/工具/工作目录）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub model: String,
    pub temperature: f32,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub system_prompt_override: Option<String>,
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
    /// 会话 token 预算（input+output 累计；超限暂停本轮）
    #[serde(default)]
    pub budget_tokens: Option<u64>,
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
        }
    }
}

/// 历史会话摘要（列表 / 恢复用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub message_count: u64,
    /// 工作空间路径（None = 全局 session）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// 会话内容（sessions.get）：消息投影 + 当前配置。客户端恢复会话时据此
/// 还原「这个会话在用什么模型」——与落流里最后一条 Meta 一致，而非全局默认
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionContent {
    pub messages: Vec<Message>,
    pub config: AgentConfig,
}

/// 排队等待投递的一条输入。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedInput {
    pub id: String,
    pub text: String,
    /// "next_step" 或 "next_turn"
    pub timing: String,
}

/// 回退点对应的消息边界。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindPointsResponse {
    pub points: Vec<RewindPoint>,
}

/// 会话的完整读模型：内容、成员、队列和等待用户处理的交互。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionView {
    pub session_id: String,
    pub content: SessionContent,
    pub roster: SessionRoster,
    pub queued_inputs: Vec<QueuedInput>,
    pub pending_approval: bool,
    pub pending_question: bool,
}

/// 创建会话的请求（客户端发给服务端，可选字段覆盖默认 AgentConfig）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
        c
    }
}

#[cfg(test)]
mod tests {
    use super::{RewindPoint, RewindPointKind};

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
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserContext {
    /// IDE 集成上下文（客户端采集的原始终端/编辑器状态文本，进环境层）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ide_context: Option<String>,
}

/// 消息进入上下文的来源（账本标注：SessionEvent::Message 落流时随事件持久，
/// 重放不丢）。回答「内容从哪来」——投递方式（排队/直发）是队列事件的维度，
/// 不进来源标记。Option::None 表示 assistant 消息（模型产出，非输入，role 已表达）。
/// Compact 值只用于派生 boundary 摘要（管理器生成、重放恢复），外部输入无此来源
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageSource {
    /// 用户输入（含排队 steer/followUp 投递后并入的——来源是用户说的话）
    User,
    /// 模型自己的产出（助手回复、工具调用）
    Assistant,
    /// 工具执行结果（含子 agent 交回，将来同形态）
    ToolResult,
    /// 环境更新注入（不落流，注入区合成；此值仅组装视图内使用）
    Environment,
    /// hook 注入的上下文（不落流）
    Hook,
    /// 压缩摘要（派生 boundary 时的头部消息）
    Compact,
    /// 子 agent 的汇报与落定通知（进主 agent 上下文）
    SubAgent,
    /// 系统通知（维护提示等非对话方来源）
    System,
    /// 异步通知（任务完成、定时器触发、工具执行中的 notify）——
    /// 进模型上下文，分账里通知开销单独可见
    Notice,
}

impl std::fmt::Display for MessageSource {
    /// 与 serde 序列化同名（snake_case）——UI 显示与线上协议一致
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::ToolResult => "tool_result",
            Self::Environment => "environment",
            Self::Hook => "hook",
            Self::Compact => "compact",
            Self::SubAgent => "sub_agent",
            Self::System => "system",
            Self::Notice => "notice",
        })
    }
}

/// 消息投递模式（忙时生效；会话空闲时两种都直接开工）。
/// 语义：两档投递时机
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    /// 下一个 step：模型本轮就看到（即时纠正「别动测试文件」这类）
    Steer,
    /// 下一个 loop：run 终止判定时续跑（缺省——「干完顺手把文档也更新了」）
    #[default]
    FollowUp,
}

// ─── 会话全景（名下执行单元）────────────────────────────────────

/// 单个执行单元的登记条目（主 agent / Sub agent / 后台 bash 通用）
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// 状态字串（主 agent 用 RunState 序列化名；bash 用登记状态列）
    pub status: String,
}

/// 会话名下执行单元的一览（进程表视图；客户端执行单元条的数据源）。
/// 主 agent 与 Sub 由内核内存侧产出，后台 bash 由登记表补齐
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRoster {
    pub main_agent: RosterEntry,
    /// fork 出生 / 派发出生的 Sub agent
    pub sub_agents: Vec<RosterEntry>,
    /// 后台 bash（登记表行投影）
    /// 会话的长任务（后台命令与持久进程；子 agent 在 sub_agents）
    pub tasks: Vec<RosterEntry>,
}

/// roster 推送通知（daemon → 客户端）：执行单元集合 / 状态一变就推，
/// 客户端收到直接替换本地快照。取代「打开面板时拉一次」的拉取式观察
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRosterNotification {
    pub session_id: String,
    pub roster: SessionRoster,
}
