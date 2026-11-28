//! 会话工作目录的一层内容（session.list_files）。
//!
//! 形状对齐桌面端的 fs:readdir：@ 文件候选直接复用同一个调用面，所以一项里
//! 带名字和绝对路径，还带「是文件还是目录」——客户端要能分开排序、分开列。

use serde::{Deserialize, Serialize};

/// 目录里的一项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    /// 绝对路径（客户端把它当 @ 候选的取值带回）
    pub path: String,
    pub is_directory: bool,
    pub is_file: bool,
}

/// session.list_files 的返回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFiles {
    pub entries: Vec<FileEntry>,
}
