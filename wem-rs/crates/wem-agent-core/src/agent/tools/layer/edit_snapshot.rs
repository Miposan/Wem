//! EditSnapshotStore — 编辑快照的存储出口
//!
//! 快照是撤销的数据层（存「本轮起点」的原文），不是内核的职责：内核只在
//! 本轮首次编辑时开一个点、每个文件存一次，存哪、怎么存由业务实现
//!（会话数据目录的布局在 wem-agent）

use std::path::Path;

/// 编辑快照的存储出口
pub trait EditSnapshotStore: Send + Sync {
    /// 开一个快照点（本轮首次编辑时）。None = 开不了，本轮编辑不存快照
    fn open_point(&self) -> Option<String>;

    /// 把一份原文存进点里；同一点里同一文件只存一次由调用方保证
    fn save_file(&self, point: &str, path: &Path) -> bool;
}
