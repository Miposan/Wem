//! EnvironmentProbe — 环境探针：这台机器上「文件夹是什么样」的事实从哪来
//!
//! 环境块与文件夹说明书要三样事实：仓库根、文件夹名、git 状态。取它们的
//! 动作（向上找 .git、跑 git 子进程、缓存多久）是业务对本机的约定——内核
//! 不起进程、不认识 git、不定采集策略，只在装配时问一次。
//! 实现住业务侧（wem-agent 的 GitProbe）；无 git 的产品换一个实现即可

use std::path::{Path, PathBuf};

pub trait EnvironmentProbe: Send + Sync {
    /// 从目录向上找仓库根；找不到返回 dir 本身
    fn repo_root(&self, dir: &Path) -> PathBuf;
    /// 文件夹名（仓库根 basename）
    fn folder_name(&self, dir: &Path) -> String;
    /// git 状态快照（分支 + 未提交变更数）；非 git 目录返回 (None, 0)。
    /// 实现自己决定要不要缓存：它挡在每次模型调用的组装路径上
    fn git_status(&self, dir: &Path) -> (Option<String>, u32);

    /// 用户级说明书的路径（跨文件夹的用户偏好，如数据根下的 AGENTS.md）；
    /// None = 这个产品没有用户级说明书。位置是业务的布局，内核不认识数据根
    fn user_instructions(&self) -> Option<PathBuf> {
        None
    }
}
