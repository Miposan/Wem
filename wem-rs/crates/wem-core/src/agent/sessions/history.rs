//! HistoryAction — 不属于 Message 的历史控制记录。
//!
//! Message 只保存实际内容；清空、压缩、回退和运行结束作为辅助历史索引，
//! 与消息列表分开存储，并在读取时共同参与投影。

use serde::{Deserialize, Serialize};

use wem_protocol::message::Message;
use wem_protocol::session::RunEnded;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HistoryAction {
    Compact {
        summary_seq: i64,
        base_len: usize,
        retained_tail: Vec<Message>,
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
        retained_tail: Vec<Message>,
        base_len: usize,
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
