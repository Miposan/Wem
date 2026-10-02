//! EnvInfo — 环境信息（model/git/tokens）

use std::path::PathBuf;

pub struct EnvInfo {
    pub model: String,
    pub working_dir: PathBuf,
    /// 项目名（工作目录的项目根 basename；启动解析一次——header 每帧
    /// 重算会持续在渲染热路径上做文件系统遍历）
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
    pub by_source: Vec<(wem_protocol::session::MessageSource, u32)>,
    /// 界面主题名（tui-state.json 持久；空 = 默认）
    pub theme_name: String,
}

impl EnvInfo {
    pub fn new(
        model: String,
        working_dir: PathBuf,
        git_branch: Option<String>,
        git_dirty: u32,
        theme_name: String,
    ) -> Self {
        let project_name = wem_protocol::project::project_name(&working_dir);
        Self {
            model,
            working_dir,
            project_name,
            git_branch,
            git_dirty,
            total_input_tokens: 0,
            total_output_tokens: 0,
            context_used: 0,
            compact: wem_protocol::context::CompactStatus::Idle,
            by_source: Vec::new(),
            theme_name,
            // 初始用全局默认窗口：新会话首帧就能显示 ctx%（后续 Usage 事件
            // 校准为模型真实窗口——loop_runner 每轮按模型声明重算后广播）
            context_max: wem_protocol::context::DEFAULT_MAX_CONTEXT_TOKENS,
        }
    }
}
