//! 历史 — 不属于消息本身的控制记录，以及它们与消息折叠出来的历史页
//!
//! HistoryAction 是账本上的第二类事实：消息只保存实际内容；清空、压缩、回退和
//! 运行结束作为辅助索引，与消息列表分开存储，并在读取时共同参与投影。
//!
//! HistoryEntry / HistoryPage 是投影的产物（内核侧读模型）：一条条消息加一处
//! 处边界。出线的 HistoryEntry 由 daemon 从这一份翻过去，消息在那边才换成
//! 接口形状。

use serde::{Deserialize, Serialize};

use crate::agent::ledger::LedgerMessage;

/// 一轮 Run 的终态类别。它记录事实，不进入模型上下文。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Completed,
    Cancelled,
    Failed,
}

/// 写入对话日志的 Run 终态事实。随 HistoryAction 落进账本，所以字段名与
/// 序列化形状是持久形状的一部分（出线那份在 wem-protocol，由 daemon 投影）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEnded {
    pub outcome: RunOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub at: String,
}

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

#[derive(Debug, Clone)]
pub struct HistoryActionRow {
    pub seq: i64,
    pub at_seq: i64,
    pub action: HistoryAction,
}

// ─── 历史页（内核侧读模型）─────────────────────────────────────

/// 界面历史里的一条事实：一条消息，或一处边界。压缩摘要只留预览——完整摘要
/// 属于事件流，历史列表要能说明「这里发生过压缩」，不该把摘要复制一遍。
#[derive(Debug, Clone)]
pub enum HistoryEntry {
    Message {
        seq: i64,
        message: LedgerMessage,
    },
    CompactBoundary {
        seq: i64,
        summary_preview: String,
        /// 压缩取代到哪一条为止（seq）：之后的原始消息（未参与压缩的尾部 +
        /// 新增）自然续上，不复制内容
        replaced_through_seq: i64,
    },
    Cleared {
        seq: i64,
    },
    Rewound {
        seq: i64,
        target_seq: i64,
        reason: String,
    },
    RunEnded {
        seq: i64,
        run: RunEnded,
    },
}

/// 单页历史。cursor 是内核生成的不透明偏移，客户端只原样带回。
#[derive(Debug, Clone, Default)]
pub struct HistoryPage {
    pub entries: Vec<HistoryEntry>,
    pub next_cursor: Option<String>,
}
