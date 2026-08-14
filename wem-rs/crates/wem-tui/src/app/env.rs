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
            context_max: 0,
        }
    }
}
