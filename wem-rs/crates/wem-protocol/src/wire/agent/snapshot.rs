//! 一个 agent 的快照：它现在的状态、历史、用量，以及任务输出的读法。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::wire::agent::kind::AgentKind;

use super::config::AgentConfig;
use super::event::AgentRunState;
use super::message::Message;
use super::pending::{PendingApprovalSnapshot, PendingQuestionSnapshot};
use super::run::RunEnded;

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
        /// 历史列表只展示“这里发生过压缩”；完整摘要属于 AgentEventLog。
        summary_preview: String,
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

/// 订阅者已经看到哪儿了。重连时带上它，内核从下一条开始补发
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct EventCursor {
    pub epoch: String,
    #[ts(type = "number")]
    pub seq: u64,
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
    /// 客户端据此判断「能不能直接派活」：is_some() 即可以，None 要先唤醒
    pub run_state: Option<AgentRunState>,
    pub config: AgentConfig,
    pub history: AgentHistoryPage,
    pub stream_epoch: String,
    #[ts(type = "number")]
    pub last_seq: u64,
    /// 续传生效时，记下「从第几条之后开始补发」。None 表示这次订阅没有续传，
    /// 快照就是全部现状，客户端要按它重建
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<u64>,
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

/// A task-output read. has_output=false means the observer should keep its
/// empty-state view instead of appending a placeholder to the output stream.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TaskOutputResult {
    pub output: String,
    pub has_output: bool,
}

/// session.task_terminate 的返回：任务是不是在这一刻被停下来的。
/// stopped=false 表示它已经结束（幂等空操作），不是失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStopped {
    pub stopped: bool,
}
