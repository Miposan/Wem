//! EnvInfo — 环境信息（model/git/tokens）

use std::path::PathBuf;

pub struct EnvInfo {
    pub model: String,
    pub working_dir: PathBuf,
    pub git_branch: Option<String>,
    pub git_dirty: u32,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub context_used: u32,
    pub context_max: u32,
}

impl EnvInfo {
    pub fn new(
        model: String,
        working_dir: PathBuf,
        git_branch: Option<String>,
        git_dirty: u32,
    ) -> Self {
        Self {
            model,
            working_dir,
            git_branch,
            git_dirty,
            total_input_tokens: 0,
            total_output_tokens: 0,
            context_used: 0,
            // 初始用全局默认窗口：新会话首帧就能显示 ctx%（后续 Usage 事件
            // 校准为模型真实窗口——loop_runner 每轮按模型声明重算后广播）
            context_max: wem_protocol::context::DEFAULT_MAX_CONTEXT_TOKENS,
        }
    }
}

/// 采集 git 状态（分支 + 脏文件数）；不在 git 仓库时返回 (None, 0)。
/// App 构造时调用，产出喂给 EnvInfo。
pub(crate) fn read_git_status(dir: &std::path::Path) -> (Option<String>, u32) {
    use std::process::Command;
    let out = match Command::new("git").args(["status", "-b", "--porcelain"]).current_dir(dir).output() {
        Ok(o) if o.status.success() => o,
        _ => return (None, 0),
    };
    let s = String::from_utf8_lossy(&out.stdout);
    let mut lines = s.lines();
    let branch = lines.next().and_then(|h| {
        h.strip_prefix("## ").map(|r| {
            let name = r.split("...").next().unwrap_or(r);
            name.split_whitespace().next().unwrap_or(name).to_string()
        })
    });
    let dirty = lines.filter(|l| !l.is_empty()).count() as u32;
    (branch, dirty)
}
