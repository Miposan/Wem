//! 统计协议 — 客户端展示 agent 运行统计所需的数据模型

use serde::{Deserialize, Serialize};

/// 单个工具的调用统计
#[derive(Debug, Clone, Default, Serialize)]
pub struct ToolStat {
    pub calls: u64,
    pub errors: u64,
}

/// 统计快照（一次性拷出，供展示/序列化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatsSnapshot {
    pub total_turns: u64,
    pub total_tokens_in: u64,
    pub total_tokens_out: u64,
    pub completed: u64,
    pub errors: u64,
    pub cancelled: u64,
    /// (工具名, 调用次数, 失败次数)，按调用次数降序
    pub tools: Vec<(String, u64, u64)>,
}
