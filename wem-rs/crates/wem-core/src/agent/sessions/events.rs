//! HistoryEvent — Agent 行为日志的持久载荷。

use serde::{Deserialize, Serialize};

use wem_protocol::message::Message;
use wem_protocol::session::AgentConfig;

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
    #[serde(alias = "session_meta")]
    AgentDefined {
        workspace: Option<String>,
        #[serde(default)]
        parent: Option<String>,
        #[serde(default)]
        name: String,
        #[serde(rename = "main_agent")]
        config: AgentConfig,
    },
    AgentConfigUpdated {
        config: AgentConfig,
    },
    #[serde(alias = "message")]
    MessageAppended {
        message: Message,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<EventCause>,
    },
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
    AgentReleased {
        summary: String,
    },
}

impl HistoryEvent {
    pub const DEFINED_TYPE_NAME: &'static str = "agent_defined";
    pub const CONFIG_UPDATED_TYPE_NAME: &'static str = "agent_config_updated";
    pub const MESSAGE_TYPE_NAME: &'static str = "message_appended";
    pub const INPUT_ENQUEUED_TYPE_NAME: &'static str = "input_enqueued";
    pub const INPUT_CLAIMED_TYPE_NAME: &'static str = "input_claimed";
    pub const COMPACTED_TYPE_NAME: &'static str = "conversation_compacted";
    pub const CLEARED_TYPE_NAME: &'static str = "conversation_cleared";
    pub const REWOUND_TYPE_NAME: &'static str = "conversation_rewound";
    pub const RELEASED_TYPE_NAME: &'static str = "agent_released";

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::AgentDefined { .. } => Self::DEFINED_TYPE_NAME,
            Self::AgentConfigUpdated { .. } => Self::CONFIG_UPDATED_TYPE_NAME,
            Self::MessageAppended { .. } => Self::MESSAGE_TYPE_NAME,
            Self::InputEnqueued { .. } => Self::INPUT_ENQUEUED_TYPE_NAME,
            Self::InputClaimed { .. } => Self::INPUT_CLAIMED_TYPE_NAME,
            Self::ConversationCompacted { .. } => Self::COMPACTED_TYPE_NAME,
            Self::ConversationCleared => Self::CLEARED_TYPE_NAME,
            Self::ConversationRewound { .. } => Self::REWOUND_TYPE_NAME,
            Self::AgentReleased { .. } => Self::RELEASED_TYPE_NAME,
        }
    }

    pub fn message(message: Message) -> Self {
        Self::MessageAppended {
            message,
            cause: None,
        }
    }
}
