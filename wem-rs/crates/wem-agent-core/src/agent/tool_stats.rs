//! Agent 运行统计（可观测性的"统计"维度）
//!
//! 全局跨 session 累计 agent 的关键指标：步数、token、工具调用、完成/出错/取消。
//! 由 AgentLoop 在 run() 循环里更新（原子操作 + 短临界区），
//! 通过 AgentStats::snapshot 查询（供 /stats 命令 / daemon HTTP 展示）。
//!
//! 内核侧只有这一份读模型；出线的 StatsSnapshot 在 wem-protocol，由 daemon 投影。

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// 单个工具的调用统计（累计器与快照共用这一份，不摊成元组）
#[derive(Debug, Clone, Default)]
pub struct ToolStat {
    pub calls: u64,
    pub errors: u64,
}

/// 统计快照（一次性拷出，供展示/序列化）
#[derive(Debug, Clone)]
pub struct StatsSnapshot {
    pub total_steps: u64,
    pub total_tokens_in: u64,
    pub total_tokens_out: u64,
    pub completed: u64,
    pub errors: u64,
    pub cancelled: u64,
    /// (工具名, 该工具的累计)，按调用次数降序
    pub tools: Vec<(String, ToolStat)>,
}

/// 全局 agent 统计（跨 session 累计）
pub struct AgentStats {
    total_steps: AtomicU64,
    total_tokens_in: AtomicU64,
    total_tokens_out: AtomicU64,
    completed: AtomicU64,
    errors: AtomicU64,
    cancelled: AtomicU64,
    tool_stats: Mutex<HashMap<String, ToolStat>>,
}

impl AgentStats {
    pub fn new() -> Self {
        Self {
            total_steps: AtomicU64::new(0),
            total_tokens_in: AtomicU64::new(0),
            total_tokens_out: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            tool_stats: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn record_step(&self) {
        self.total_steps.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_tokens(&self, in_tokens: u64, out_tokens: u64) {
        self.total_tokens_in.fetch_add(in_tokens, Ordering::Relaxed);
        self.total_tokens_out
            .fetch_add(out_tokens, Ordering::Relaxed);
    }

    pub(crate) fn record_tools(&self, tools: &[(&str, bool)]) {
        let mut map = self.tool_stats.lock().unwrap_or_else(|e| e.into_inner());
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

    pub fn snapshot(&self) -> StatsSnapshot {
        let tool_stats = self.tool_stats.lock().unwrap_or_else(|e| e.into_inner());
        let mut tools: Vec<(String, ToolStat)> = tool_stats
            .iter()
            .map(|(name, stat)| (name.clone(), stat.clone()))
            .collect();
        tools.sort_by_key(|(_, stat)| std::cmp::Reverse(stat.calls));
        StatsSnapshot {
            total_steps: self.total_steps.load(Ordering::Relaxed),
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
        s.record_step();
        s.record_step();
        s.record_tokens(100, 50);
        s.record_tokens(200, 80);
        s.record_tools(&[("read_file", false), ("grep", false), ("shell_exec", true)]);
        s.record_completed();
        s.record_error();

        let snap = s.snapshot();
        assert_eq!(snap.total_steps, 2);
        assert_eq!(snap.total_tokens_in, 300);
        assert_eq!(snap.total_tokens_out, 130);
        assert_eq!(snap.completed, 1);
        assert_eq!(snap.errors, 1);
        assert_eq!(snap.tools.len(), 3);
        let read_file = snap.tools.iter().find(|(n, _)| n == "read_file").unwrap();
        assert_eq!(read_file.1.errors, 0);
        let shell = snap.tools.iter().find(|(n, _)| n == "shell_exec").unwrap();
        assert_eq!(shell.1.errors, 1);
    }

    #[test]
    fn tool_stats_sort_by_calls_desc() {
        let s = AgentStats::new();
        s.record_tools(&[("grep", false), ("grep", false), ("read_file", false)]);
        let snap = s.snapshot();
        assert_eq!(snap.tools[0].0, "grep");
        assert_eq!(snap.tools[0].1.calls, 2);
    }
}
