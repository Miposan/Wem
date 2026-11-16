//! EnvInfo — 环境信息（model/git/tokens）

use std::path::PathBuf;

pub struct EnvInfo {
    pub model: String,
    pub working_dir: PathBuf,
    /// 项目名（工作目录的项目根 basename）。由内核采集后回填（workspace.info），
    /// 渲染只读它——不在渲染热路径上做文件系统遍历
    pub project_name: String,
    pub git_branch: Option<String>,
    pub git_dirty: u32,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub context_used: u32,
    pub context_max: u32,
    /// 后台压缩状态（Usage 事件携带；/status 展示）
    pub compact: wem_protocol::context::CompactStatus,
    /// 按来源分账（Usage 事件携带；/status 展示「上下文被什么吃掉了」）
    pub by_kind: Vec<(wem_protocol::message::MessageKind, u32)>,
    /// 界面主题名（tui-state.json 持久；空 = 默认）
    pub theme_name: String,
}

impl EnvInfo {
    /// `ws` 由内核采集（workspace.info RPC）——项目名与 git 状态的唯一来源，
    /// 客户端不自己跑 git、不自己遍历目录找项目根
    pub fn new(
        model: String,
        working_dir: PathBuf,
        ws: wem_protocol::project::WorkspaceInfo,
        theme_name: String,
    ) -> Self {
        Self {
            model,
            working_dir,
            project_name: ws.name,
            git_branch: ws.git_branch,
            git_dirty: ws.git_dirty,
            total_input_tokens: 0,
            total_output_tokens: 0,
            context_used: 0,
            compact: wem_protocol::context::CompactStatus::Idle,
            by_kind: Vec::new(),
            theme_name,
            // 初始用全局默认窗口：新会话首帧就能显示 ctx%（后续 Usage 事件
            // 校准为模型真实窗口——loop_runner 每轮按模型声明重算后广播）
            context_max: wem_protocol::context::DEFAULT_MAX_CONTEXT_TOKENS,
        }
    }

    /// 会话切换时清空用量快照。下一次 Usage 事件到来前，界面显示的是新会话
    /// 的空状态，而不是上一个会话的 token、上下文与压缩状态
    pub fn reset_usage(&mut self) {
        self.total_input_tokens = 0;
        self.total_output_tokens = 0;
        self.context_used = 0;
        self.context_max = wem_protocol::context::DEFAULT_MAX_CONTEXT_TOKENS;
        self.compact = wem_protocol::context::CompactStatus::Idle;
        self.by_kind.clear();
    }

    /// Restore the context chips when an existing session snapshot is loaded.
    /// Token totals are intentionally omitted: `AgentUsageSnapshot` describes the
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
            project_name: String::new(),
            git_branch: None,
            git_dirty: 0,
            total_input_tokens: 0,
            total_output_tokens: 0,
            context_used: 0,
            context_max: 1,
            compact: wem_protocol::context::CompactStatus::Idle,
            by_kind: Vec::new(),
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
}
