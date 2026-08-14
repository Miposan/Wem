//! Agent 运行统计（可观测性的"统计"维度）
//!
//! 全局跨 session 累计 agent 的关键指标：轮数、token、工具调用、完成/出错/取消。
//! 由 AgentLoop 在 run() 循环里更新（原子操作 + 短临界区），
//! 通过 [`AgentStats::snapshot`] 查询（供 `/stats` 命令 / daemon HTTP 展示）。
//!
//! 设计：纯数据聚合器，不依赖任何上层（不知道 TUI/HTTP 的存在），
//! 只接收 AgentLoop 喂入的事实数据。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// 全局 agent 统计（跨 session 累计）
pub struct AgentStats {
    total_turns: AtomicU64,          // 累计轮数（LLM 调用次数）
    total_tokens_in: AtomicU64,      // 累计输入 token
    total_tokens_out: AtomicU64,     // 累计输出 token
    completed: AtomicU64,            // 正常完成次数
    errors: AtomicU64,               // 出错次数
    cancelled: AtomicU64,            // 用户取消次数
    tool_stats: Mutex<HashMap<String, ToolStat>>, // 工具名 → 调用统计
}

/// 单个工具的调用统计
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ToolStat {
    pub calls: u64,   // 调用次数
    pub errors: u64,  // 失败次数
}

/// 统计快照（一次性拷出，供展示/序列化；脱离内部锁）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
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

impl AgentStats {
    pub fn new() -> Self {
        Self {
            total_turns: AtomicU64::new(0),
            total_tokens_in: AtomicU64::new(0),
            total_tokens_out: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            tool_stats: Mutex::new(HashMap::new()),
        }
    }

    // ─── 内部更新（AgentLoop 调用）──────────────

    /// 记录一轮 LLM 调用
    pub(crate) fn record_turn(&self) {
        self.total_turns.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录 token 用量（每轮 output.usage）
    pub(crate) fn record_tokens(&self, in_tokens: u64, out_tokens: u64) {
        self.total_tokens_in.fetch_add(in_tokens, Ordering::Relaxed);
        self.total_tokens_out.fetch_add(out_tokens, Ordering::Relaxed);
    }

    /// 记录一轮工具执行结果。`tools` 是已配对的 (工具名, 是否失败) 列表。
    pub(crate) fn record_tools(&self, tools: &[(&str, bool)]) {
        let mut map = self.tool_stats.lock().unwrap();
        for (name, is_error) in tools {
            let stat = map.entry((*name).to_string()).or_default();
            stat.calls += 1;
            if *is_error {
                stat.errors += 1;
            }
        }
    }

    pub(crate) fn record_completed(&self) {
        self.completed.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_error(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_cancelled(&self) {
        self.cancelled.fetch_add(1, Ordering::Relaxed);
    }

    // ─── 查询 ────────────────────────────────────

    /// 一次性快照（脱离内部锁，供展示/序列化）
    pub fn snapshot(&self) -> StatsSnapshot {
        let tool_stats = self.tool_stats.lock().unwrap();
        let mut tools: Vec<(String, u64, u64)> = tool_stats
            .iter()
            .map(|(name, s)| (name.clone(), s.calls, s.errors))
            .collect();
        // 按调用次数降序（最常用的工具排前面）
        tools.sort_by(|a, b| b.1.cmp(&a.1));
        StatsSnapshot {
            total_turns: self.total_turns.load(Ordering::Relaxed),
            total_tokens_in: self.total_tokens_in.load(Ordering::Relaxed),
            total_tokens_out: self.total_tokens_out.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Relaxed),
            tools,
        }
    }
}

impl Default for AgentStats {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_snapshots() {
        let s = AgentStats::new();
        s.record_turn();
        s.record_turn();
        s.record_tokens(100, 50);
        s.record_tokens(200, 80);
        s.record_tools(&[("file_read", false), ("grep", false), ("shell_exec", true)]);
        s.record_completed();
        s.record_error();

        let snap = s.snapshot();
        assert_eq!(snap.total_turns, 2);
        assert_eq!(snap.total_tokens_in, 300);
        assert_eq!(snap.total_tokens_out, 130);
        assert_eq!(snap.completed, 1);
        assert_eq!(snap.errors, 1);
        assert_eq!(snap.tools.len(), 3);
        // 按调用次数降序：都是 1 次，顺序稳定即可，验证内容存在
        let file_read = snap.tools.iter().find(|(n, _, _)| n == "file_read").unwrap();
        assert_eq!(file_read.2, 0); // 无失败
        let shell = snap.tools.iter().find(|(n, _, _)| n == "shell_exec").unwrap();
        assert_eq!(shell.2, 1); // 1 次失败
    }

    #[test]
    fn tool_stats_sort_by_calls_desc() {
        let s = AgentStats::new();
        s.record_tools(&[("grep", false), ("grep", false), ("file_read", false)]);
        let snap = s.snapshot();
        assert_eq!(snap.tools[0].0, "grep", "grep 调用 2 次应排第一");
        assert_eq!(snap.tools[0].1, 2);
    }
}
