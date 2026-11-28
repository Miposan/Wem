//! 会话：它的摘要、完整快照、名下的执行单元，以及创建它的请求。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::config::AgentConfig;
use super::run::QueuedInput;
use super::snapshot::AgentSnapshot;

/// 历史会话摘要（列表 / 恢复用）
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    #[ts(type = "number")]
    pub message_count: u64,
    /// 文件夹路径（None = 全局 session）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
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

/// sessions.list 的返回：会话摘要清单。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionList {
    pub sessions: Vec<SessionSummary>,
}

/// sessions.create 的返回：新建会话的 id。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CreatedSession {
    pub session_id: String,
}

/// session.search 的返回：命中的消息正文，按时间顺序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearch {
    pub hits: Vec<String>,
}

/// agent.error 通知的参数。
///
/// session.send 的 rpc 已经回了 ok，启动失败（忙、重复请求、写对话记录失败）
/// 与实时事件流落后都走这条通知；不消费它的客户端会永远停在「正在生成」。
/// 一条连接只订一个会话，但把 session_id 带上，收通知的一侧不必记上下文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AgentErrorNotification {
    pub session_id: String,
    /// 给人看的一句话
    pub error: String,
}

/// 会话的完整读模型：内容、成员、队列和等待用户处理的交互。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionSnapshot {
    pub session_id: String,
    pub folder: Option<String>,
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
    /// 会话归属的文件夹（绝对路径；None = 不归属任何文件夹，也就是全局助手）
    pub folder: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
    /// true = 全局助手会话（folder 归 NULL；working_dir 由 daemon 填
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
        if let Some(d) = r.folder {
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
