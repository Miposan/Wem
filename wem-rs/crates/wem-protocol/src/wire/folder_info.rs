//! 工作区的形状 — folder.info 的返回、folders.list 的返回与它的行
//!
//! 只有两端传的形状：客户端拿它展示，内核按它填值。采集动作（跑 git、向上找
//! 仓库根）在 wem-agent 的 folder.rs；目录约定（数据根、家目录、文件夹的规范
//! 形态）在 wem-layout。客户端要这些信息时经 folder.info 取，不自己跑 git。

use serde::{Deserialize, Serialize};

/// 文件夹汇总行（folders.list 的行）：该文件夹会话集合的聚合摘要
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderSummary {
    /// 工作目录绝对路径（文件夹的唯一标识；与 Session.folder 同源）
    pub folder: String,
    /// 该文件夹的会话数
    pub session_count: u64,
    /// 最近活跃时间（ISO 8601，取该组 MAX(updated_at)）
    pub last_active: String,
}

/// folders.list 的返回：每个有会话活动的文件夹一行。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderList {
    pub folders: Vec<FolderSummary>,
}

/// 文件夹信息（folder.info 的返回）：客户端展示用——文件夹名、当前分支、
/// 未提交变更数。数据由内核采集（同一份也进模型的环境快照），客户端不再
/// 自己跑 git。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderInfo {
    /// 文件夹名（仓库根 basename；非 git 目录退回目录名）
    pub name: String,
    /// 当前分支；非 git 目录为 None
    pub git_branch: Option<String>,
    /// 未提交变更数
    pub git_dirty: u32,
}
