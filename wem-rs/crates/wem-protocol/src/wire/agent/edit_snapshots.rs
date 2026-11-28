//! 编辑快照点（session.snapshots）：改文件之前存下的那几份。
//!
//! 只出线这几项：点的 id、建的时刻、存了哪些文件。存储侧还记着每个文件的
//! 副本名和「原来在不在」，那些是恢复时用的，客户端不需要也不该依赖。

use serde::{Deserialize, Serialize};

/// 快照点里的一份文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditSnapshotFile {
    /// 原文件绝对路径
    pub path: String,
    pub size: u64,
}

/// 一个编辑快照点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditSnapshot {
    /// 点 id，session.rewind 的 point 参数就给它
    pub id: String,
    /// 建立时刻（ISO 8601）
    pub created_at: String,
    pub files: Vec<EditSnapshotFile>,
}

/// session.snapshots 的返回：按时间倒序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshots {
    pub snapshots: Vec<EditSnapshot>,
}
