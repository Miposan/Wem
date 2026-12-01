//! 历史 — 账本上消息之外的第二类事实
//!
//! 消息只保存实际内容；清空、压缩、回退和运行结束作为辅助索引，与消息列表分开
//! 存储，并在读取时共同参与投影。这几个形状住在账本这一层：写侧（HistoryWrite）
//! 与读侧（repo 的折叠）都认识它们，谁都不必抬头去看会话域。

use serde::{Deserialize, Serialize};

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
