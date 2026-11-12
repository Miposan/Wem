//! HistoryEvent — 对话写入指令。
//!
//! 消息和对话边界持久化到 agent_event_logs；Input* 指令路由到
//! agent_inputs，不进入对话历史。

use serde::{Deserialize, Serialize};

use wem_protocol::message::Message;

pub const MAIN_ACTOR: &str = "main";
pub const USER_ACTOR: &str = "user";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum EventCause {
    UserRequest { request_id: String },
    SubAgentReport { agent_id: String },
    TaskCompleted { task_id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HistoryEvent {
    #[serde(alias = "message")]
    MessageAppended {
        message: Message,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<EventCause>,
    },
    #[serde(alias = "input_queued")]
    InputEnqueued {
        id: String,
        delivery: wem_protocol::session::DeliveryMode,
        message: Message,
    },
    InputClaimed {
        ids: Vec<String>,
    },
    #[serde(alias = "compact_boundary")]
    ConversationCompacted {
        summary: Message,
        retained_tail: Vec<Message>,
        /// 摘要快照包含的消息数。重放时用它区分快照尾部与摘要期间
        /// 已经追加的消息，后者必须原样接在折叠结果之后。
        base_len: usize,
    },
    #[serde(alias = "cleared")]
    ConversationCleared,
    #[serde(alias = "rewound")]
    ConversationRewound {
        target_seq: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot_point: Option<String>,
        reason: String,
    },
    #[serde(alias = "run_ended")]
    RunEnded {
        run: wem_protocol::session::RunEnded,
    },
}

impl HistoryEvent {
    pub const MESSAGE_TYPE_NAME: &'static str = "message_appended";
    pub const INPUT_ENQUEUED_TYPE_NAME: &'static str = "input_enqueued";
    pub const INPUT_CLAIMED_TYPE_NAME: &'static str = "input_claimed";
    pub const COMPACTED_TYPE_NAME: &'static str = "conversation_compacted";
    pub const CLEARED_TYPE_NAME: &'static str = "conversation_cleared";
    pub const REWOUND_TYPE_NAME: &'static str = "conversation_rewound";
    pub const RUN_ENDED_TYPE_NAME: &'static str = "run_ended";

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::MessageAppended { .. } => Self::MESSAGE_TYPE_NAME,
            Self::InputEnqueued { .. } => Self::INPUT_ENQUEUED_TYPE_NAME,
            Self::InputClaimed { .. } => Self::INPUT_CLAIMED_TYPE_NAME,
            Self::ConversationCompacted { .. } => Self::COMPACTED_TYPE_NAME,
            Self::ConversationCleared => Self::CLEARED_TYPE_NAME,
            Self::ConversationRewound { .. } => Self::REWOUND_TYPE_NAME,
            Self::RunEnded { .. } => Self::RUN_ENDED_TYPE_NAME,
        }
    }

    pub fn message(message: Message) -> Self {
        Self::MessageAppended {
            message,
            cause: None,
        }
    }
}
