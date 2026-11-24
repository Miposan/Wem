//! HistoryAction — 不属于 Message 的历史控制记录。
//!
//! Message 只保存实际内容；清空、压缩、回退和运行结束作为辅助历史索引，
//! 与消息列表分开存储，并在读取时共同参与投影。

use serde::{Deserialize, Serialize};

use wem_protocol::agent::message::Message;
use wem_protocol::agent::run::RunEnded;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HistoryAction {
    Compact {
        summary_seq: i64,
        /// 压缩取代到哪一条为止（seq）：上下文 = 压缩消息 + seq 更大的原始消息
        replaced_through_seq: i64,
    },
    Clear,
    Rewind {
        target_seq: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot_point: Option<String>,
        reason: String,
    },
    RunEnded {
        run: RunEnded,
    },
}

impl HistoryAction {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Compact { .. } => "compact",
            Self::Clear => "clear",
            Self::Rewind { .. } => "rewind",
            Self::RunEnded { .. } => "run_ended",
        }
    }
}

/// 写入历史时使用的命令。Message 和 HistoryAction 分别路由到各自存储。
#[derive(Debug, Clone)]
pub enum HistoryWrite {
    Message(Message),
    Compact {
        summary: Message,
        /// 被取代的前导消息条数（从当前消息列表头部算起）；0 = 只写了压缩消息。
        /// 账本据此换算成边界 seq，尾部内容不复制
        replaced_messages: usize,
    },
    Clear,
    Rewind {
        target_seq: i64,
        snapshot_point: Option<String>,
        reason: String,
        notice: Message,
    },
    RunEnded {
        run: RunEnded,
    },
}

#[derive(Debug, Clone)]
pub struct HistoryActionRow {
    pub seq: i64,
    pub at_seq: i64,
    pub action: HistoryAction,
}
