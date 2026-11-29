//! EnvInfo — 环境信息（model/git/tokens）

use std::path::PathBuf;

/// 上下文占用告警阈值（百分比）。状态栏芯片与上下文页进度条共用这一组——
/// 此前两处各写一套（芯片 80/95、页内 75/85），同一个会话头上还是黄色、
/// 翻到上下文页已经变红了
pub const CONTEXT_WARN_PCT: u32 = 80;
pub const CONTEXT_CRIT_PCT: u32 = 95;

/// 上下文占用百分比（唯一算式：状态栏主视图芯片、子 agent 芯片与 /status
/// 共用它）。窗口未知（max = 0）回 None——界面不显示 0%
pub fn context_percent(used: u32, max: u32) -> Option<u32> {
    if max == 0 {
        return None;
    }
    Some(used.saturating_mul(100) / max)
}

/// 输入缓存命中率（唯一算式：主视图与子 agent 芯片共用它）。还没观测到
/// 任何上报（total == 0）回 None——不显示 0%；异常数据（命中 > 输入）钳到 100%
pub fn cache_hit_percent(total_input: u64, total_cached: u64) -> Option<u32> {
    if total_input == 0 {
        return None;
    }
    let hits = total_cached.min(total_input);
    Some((hits * 100 / total_input) as u32)
}

/// 一次上报的用量（Usage 事件里服务商回报的那一份）。累计值回答「这个会话花了
/// 多少」，单次值回答「这一轮花了多少、缓存省了多少」——降本优化看的是后者
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastUsageReport {
    pub input: u32,
    pub cached: u32,
    pub output: u32,
}

pub struct EnvInfo {
    pub model: String,
    pub working_dir: PathBuf,
    /// 文件夹名（工作目录的仓库根 basename）。由内核采集后回填（folder.info），
    /// 渲染只读它——不在渲染热路径上做文件系统遍历
    pub folder_name: String,
    pub git_branch: Option<String>,
    pub git_dirty: u32,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    /// 累计命中缓存的输入 token（Usage 事件携带；input_tokens 的子集）
    pub total_cached_input_tokens: u64,
    pub context_used: u32,
    pub context_max: u32,
    /// 后台压缩状态（Usage 事件携带；/status 展示）
    pub compact: wem_protocol::wire::agent::context::CompactStatus,
    /// 按来源分账（Usage 事件携带；/status 展示「上下文被什么吃掉了」）
    pub by_kind: Vec<(wem_protocol::wire::agent::message::MessageKind, u32)>,
    /// 最近一次上报的用量（/status「上一轮上报」行）
    pub last_usage_report: Option<LastUsageReport>,
    /// 界面主题名（tui-state.json 持久；空 = 默认）
    pub theme_name: String,
}

impl EnvInfo {
    /// ws 由内核采集（folder.info RPC）——文件夹名与 git 状态的唯一来源，
    /// 客户端不自己跑 git、不自己遍历目录找仓库根
    pub fn new(
        model: String,
        working_dir: PathBuf,
        ws: wem_protocol::wire::folder_info::FolderInfo,
        theme_name: String,
    ) -> Self {
        Self {
            model,
            working_dir,
            folder_name: ws.name,
            git_branch: ws.git_branch,
            git_dirty: ws.git_dirty,
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_cached_input_tokens: 0,
            context_used: 0,
            compact: wem_protocol::wire::agent::context::CompactStatus::Idle,
            by_kind: Vec::new(),
            last_usage_report: None,
            theme_name,
            // 初始用全局默认窗口：新会话首帧就能显示 ctx%（后续 Usage 事件
            // 校准为模型真实窗口——loop_runner 每轮按模型声明重算后广播）
            context_max: wem_protocol::wire::agent::context::DEFAULT_MAX_CONTEXT_TOKENS,
        }
    }

    /// 会话切换时清空用量快照。下一次 Usage 事件到来前，界面显示的是新会话
    /// 的空状态，而不是上一个会话的 token、上下文与压缩状态
    pub fn reset_usage(&mut self) {
        self.total_input_tokens = 0;
        self.total_output_tokens = 0;
        self.total_cached_input_tokens = 0;
        self.context_used = 0;
        self.context_max = wem_protocol::wire::agent::context::DEFAULT_MAX_CONTEXT_TOKENS;
        self.compact = wem_protocol::wire::agent::context::CompactStatus::Idle;
        self.by_kind.clear();
        self.last_usage_report = None;
    }

    /// 记录一次上报的用量（每条带回报的 Usage 事件更新；累计与单次分开存）
    pub fn record_usage_report(&mut self, input: u32, cached: u32, output: u32) {
        self.last_usage_report = Some(LastUsageReport {
            input,
            cached,
            output,
        });
    }

    /// 输入缓存命中率：累计命中 token / 累计输入 token。还没观测到任何上报
    /// 时回 None（状态栏不显示，而不是显示 0%）
    pub fn cache_hit_percent(&self) -> Option<u32> {
        cache_hit_percent(self.total_input_tokens, self.total_cached_input_tokens)
    }

    /// 最近一次上报的缓存命中率。header 的 cache 芯片用它。
    ///
    /// 累计平均一收敛就不再动，压缩、改前缀造成的回退会被平均掉——芯片要回答的是
    /// 「现在这一轮缓得住吗」，所以取最近一次上报；累计值留给 /status。
    pub fn last_cache_hit_percent(&self) -> Option<u32> {
        let last = self.last_usage_report?;
        cache_hit_percent(last.input as u64, last.cached as u64)
    }

    /// 上下文占用百分比（context_used / context_max）。窗口未知（max = 0）时
    /// 回 None——界面不显示 0%（与 cache_hit_percent 同口径）。
    /// 状态栏芯片与 /status 共用它：占用率只在这里算一次
    pub fn context_percent(&self) -> Option<u32> {
        context_percent(self.context_used, self.context_max)
    }

    /// Restore the context chips when an existing session snapshot is loaded.
    /// Token totals are intentionally omitted: AgentUsageSnapshot describes the
    /// latest request, while the header totals are cumulative for this client run.
    pub fn restore_context_usage(&mut self, used: u32, max: u32) {
        if max == 0 {
            return;
        }
        self.context_used = used;
        self.context_max = max;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> EnvInfo {
        EnvInfo {
            model: String::new(),
            working_dir: std::path::PathBuf::new(),
            folder_name: String::new(),
            git_branch: None,
            git_dirty: 0,
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_cached_input_tokens: 0,
            context_used: 0,
            context_max: 1,
            compact: wem_protocol::wire::agent::context::CompactStatus::Idle,
            by_kind: Vec::new(),
            last_usage_report: None,
            theme_name: String::new(),
        }
    }

    #[test]
    fn context_usage_can_be_restored_from_a_session_snapshot() {
        let mut info = env();
        info.reset_usage();
        info.restore_context_usage(25_000, 200_000);

        assert_eq!(info.context_used, 25_000);
        assert_eq!(info.context_max, 200_000);
    }

    /// 缓存命中率：无观测不显示；按累计值算；异常数据钳到 100%；reset 清零
    #[test]
    fn cache_hit_percent_from_cumulative_tokens() {
        let mut info = env();
        assert_eq!(info.cache_hit_percent(), None, "没有上报时不显示");

        info.total_input_tokens = 10_000;
        info.total_cached_input_tokens = 7_500;
        assert_eq!(info.cache_hit_percent(), Some(75));

        info.total_cached_input_tokens = 20_000;
        assert_eq!(info.cache_hit_percent(), Some(100), "异常数据不出现 >100%");

        info.reset_usage();
        assert_eq!(info.cache_hit_percent(), None);
    }

    /// 最近一次上报的命中率：跟着最新一条走，累计值不动
    #[test]
    fn last_cache_hit_percent_follows_the_latest_report() {
        let mut info = env();
        assert_eq!(info.last_cache_hit_percent(), None, "没有上报时不显示");

        info.record_usage_report(10_000, 9_000, 100);
        assert_eq!(info.last_cache_hit_percent(), Some(90));

        info.total_input_tokens = 10_000;
        info.total_cached_input_tokens = 9_000;
        // 压缩之后前缀变了：这一次一个都没命中
        info.record_usage_report(1_000, 0, 100);
        assert_eq!(info.last_cache_hit_percent(), Some(0), "芯片跟着最近一次");
        assert_eq!(info.cache_hit_percent(), Some(90), "累计值保持原样");
    }

    /// 上下文占用率：窗口未知（max = 0）不显示；否则一处算准（状态栏与 /status 同源）
    #[test]
    fn context_percent_single_source() {
        let mut info = env();
        info.context_max = 0;
        assert_eq!(info.context_percent(), None, "窗口未知时不显示 0%");

        info.context_max = 100_000;
        info.context_used = 50_000;
        assert_eq!(info.context_percent(), Some(50));

        info.context_used = 1;
        info.context_max = 3;
        assert_eq!(info.context_percent(), Some(33), "整数除法按位截断");

        // 越界（used > max）如实报出 >100%，不 panic
        info.context_used = 400;
        info.context_max = 100;
        assert_eq!(info.context_percent(), Some(400));
    }
}
